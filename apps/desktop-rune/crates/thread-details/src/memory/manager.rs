use std::collections::HashMap;
use std::sync::Arc;

use rune::{Color, Cx, El, TextEdit, TextStyle, Tx, col, el, row, text};
use t3_core::{App, Route, ThreadRef, intent};
use t3_prefs::{t, tr};
use t3_store::Store;
use t3_ui::{Button, ButtonSize, Dialog, FieldSize, Icon, agent_icon, font, icon, search_input};

use super::process::{Entry, Group, Owner};
use super::{cpu, enabled};
use crate::row as rows;
use crate::state::{Details, state};

pub(super) const KEY: &str = "local-task-manager";

// A thread can have both terminal processes and agent processes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Row {
    Thread(Arc<str>),
    Service(Owner, bool),
}

impl From<&Group> for Row {
    fn from(group: &Group) -> Self {
        match &group.thread {
            Some(id) => Self::Thread(id.clone()),
            None => Self::Service(group.owner, group.shared),
        }
    }
}

#[derive(Default)]
pub(super) struct View {
    query: TextEdit,
    filter: Option<Owner>,
    processes: bool,
    by_cpu: bool,
    ascending: bool,
    expanded: Option<Row>,
}

fn view(app: &mut App) -> &mut View {
    &mut app.get_mut::<Details>().memory.manager
}

pub(super) fn open(app: &mut App, tx: &mut Tx) {
    let expanded =
        state(app).memory.session.as_ref().map(|thread| Row::Thread(thread.thread.clone()));
    *view(app) = View { expanded, ..View::default() };
    t3_ui::open(app, tx, KEY);
}

impl Owner {
    fn name(self, app: &App) -> String {
        match self {
            Self::App => "T3 Code".into(),
            Self::Codex => "Codex".into(),
            Self::Claude => "Claude".into(),
            Self::Other => t(app, "Other", &[]),
        }
    }

    fn color(self, app: &App) -> Color {
        match self {
            Self::App => Color::srgb_u8(169, 134, 238),
            Self::Claude => Color::srgb_u8(222, 130, 96),
            Self::Codex => Color::srgb_u8(105, 157, 236),
            Self::Other => app.colors.text_muted,
        }
    }

    fn mark(self, app: &App) -> El {
        match self {
            Self::Claude => agent_icon(app, "claudeAgent", 16.0),
            Self::Codex => agent_icon(app, "codex", 16.0),
            Self::App => icon(Icon::Monitor, 16.0).color(self.color(app)),
            Self::Other => icon(Icon::Terminal, 16.0).color(self.color(app)),
        }
    }
}

fn summary(app: &App, entries: &[Entry], narrow: bool) -> El {
    let total: u64 = entries.iter().map(|p| p.bytes).sum();
    let mut strip = row().w_full().h(9.0).gap(2.0);
    let mut legend = if narrow { col().w_full() } else { row().w_full().gap(8.0) };
    for owner in [Owner::Claude, Owner::Codex, Owner::App, Owner::Other] {
        let bytes: u64 = entries.iter().filter(|p| p.group.owner == owner).map(|p| p.bytes).sum();
        if bytes == 0 {
            continue;
        }
        let color = owner.color(app);
        strip = strip.child(
            el().grow(bytes as f32 / total as f32 * 100.0)
                .min_w(2.0)
                .h_full()
                .radius(2.0)
                .fill(color),
        );
        let checked = state(app).memory.manager.filter == Some(owner);
        let dot = el().size(8.0, 8.0).radius(2.0).fill(color);
        let label = format!("{}  {}", owner.name(app), tr(app).bytes(bytes));
        let btn = Button::new(label)
            .key(format!("filter-{owner:?}"))
            .size(ButtonSize::Compact)
            .ghost()
            .pressed(checked)
            .lead_el(dot)
            .on_press(move |app, tx| {
                let v = view(app);
                v.filter = (!checked).then_some(owner);
                v.expanded = None;
                tx.animated();
            });
        legend = legend.child(btn.build(app));
    }
    let label = t(app, "Estimated resident memory", &[]);
    let amount = if entries.is_empty() { t(app, "Unavailable", &[]) } else { tr(app).bytes(total) };
    let value = text(amount).font(TextStyle::new(26.0, 550.0)).color(app.colors.text);
    let mut top = row().w_full().items_center().child(
        col().grow(1.0).gap(6.0).child(rows::note(label, app.colors.text_muted)).child(value),
    );
    let totals = &state(app).memory.totals;
    if !narrow && totals.len() >= 2 {
        top = top.child(el().w(264.0).child(super::chart(app, totals)));
    }
    col().w_full().gap(8.0).child(top).child(strip).child(legend)
}

fn tools(app: &App, narrow: bool) -> El {
    let v = &state(app).memory.manager;
    let mut tabs = row().items_center().gap(4.0);
    for (processes, title) in [(false, "Threads"), (true, "Processes")] {
        tabs = tabs.child(
            Button::new(t(app, title, &[]))
                .key(title)
                .ghost()
                .pressed(processes == v.processes)
                .size(ButtonSize::Compact)
                .on_press(move |app, tx| {
                    view(app).processes = processes;
                    tx.animated();
                })
                .build(app),
        );
    }
    let search = search_input(&v.query, t(app, "Search", &[]), FieldSize::Compact)
        .on_edit(|app: &mut App| &mut view(app).query)
        .build(&app.kit);
    if narrow {
        col().w_full().gap(6.0).child(tabs).child(search)
    } else {
        row()
            .w_full()
            .items_center()
            .child(tabs)
            .child(el().grow(1.0))
            .child(el().w(205.0).child(search))
    }
}

fn heading(app: &App) -> El {
    let v = &state(app).memory.manager;
    let title = if v.processes { "Process" } else { "Thread or service" };
    let mut head = row()
        .w_full()
        .items_center()
        .px(6.0)
        .child(rows::note(t(app, title, &[]), app.colors.text_muted).grow(1.0));
    for (by_cpu, label, width) in [(false, "Memory", 86.0), (true, "CPU", 68.0)] {
        let mut button =
            Button::new(t(app, label, &[])).key(label).ghost().size(ButtonSize::Compact);
        if by_cpu == v.by_cpu {
            button = button.lead(if v.ascending { Icon::ArrowUp } else { Icon::ArrowDown });
        }
        let button = button.on_press(move |app, tx| {
            let v = view(app);
            v.ascending = v.by_cpu == by_cpu && !v.ascending;
            v.by_cpu = by_cpu;
            tx.animated();
        });
        head = head.child(row().w(width).justify_end().child(button.build(app)));
    }
    head
}

fn group_name(app: &App, thread: &ThreadRef, group: &Group) -> String {
    if let Some(id) = &group.thread {
        if let Some(record) =
            app.get::<Store>().shell(&thread.environment).and_then(|shell| shell.thread(id))
        {
            return record.title.clone();
        }
        return t(app, "Unknown thread", &[]);
    }
    if group.shared {
        return t(app, "Shared Codex server", &[]);
    }
    if group.owner == Owner::App {
        return group.owner.name(app);
    }
    format!("{} · {}", group.owner.name(app), t(app, "Unassigned", &[]))
}

fn numbers(app: &App, line: El, entries: &[&Entry]) -> El {
    let bytes = tr(app).bytes(entries.iter().map(|p| p.bytes).sum());
    let mut line = line;
    for (value, width) in [(bytes, 86.0), (cpu(entries), 68.0)] {
        line = line.child(row().w(width).justify_end().child(
            text(value).font(font::SMALL.features("'tnum' 1")).color(app.colors.text_prose),
        ));
    }
    line
}

fn process_row(app: &App, entry: &Entry, narrow: bool, nested: bool) -> El {
    let name = rows::name(app, entry.name.clone()).help(entry.name.clone());
    let pid = rows::note(format!("PID {}", entry.pid), app.colors.text_muted);
    let mut line = row().w_full().px(12.0).items_center().h(if narrow { 46.0 } else { 32.0 });
    if !nested {
        line = line.child(entry.group.owner.mark(app));
    }
    let words = if narrow {
        col().min_w(0.0).grow(1.0).h(37.0)
    } else {
        row().min_w(0.0).grow(1.0).items_center()
    };
    let words = words.pl(if nested { 20.0 } else { 8.0 }).child(name).child(pid);
    numbers(app, line.child(words), &[entry])
}

fn table(app: &App, thread: &ThreadRef, narrow: bool) -> El {
    let monitor = &state(app).memory;
    let v = &monitor.manager;
    let query = v.query.text.trim().to_lowercase();
    let mut groups: HashMap<Row, Vec<&Entry>> = HashMap::new();
    let mut rows = Vec::new();
    for p in &monitor.entries {
        if v.filter.is_some_and(|owner| owner != p.group.owner) {
            continue;
        }
        if v.processes {
            rows.push((Row::from(&p.group), vec![p]));
        } else {
            groups.entry(Row::from(&p.group)).or_default().push(p);
        }
    }
    rows.extend(groups);
    // A process-name or PID search should still show the full thread total.
    if !query.is_empty() {
        rows.retain(|(_, parts)| {
            group_name(app, thread, &parts[0].group).to_lowercase().contains(&query)
                || parts.iter().any(|p| {
                    p.name.to_lowercase().contains(&query)
                        || p.pid.to_string().contains(&query)
                        || p.group.owner.name(app).to_lowercase().contains(&query)
                })
        });
    }
    rows.sort_by_cached_key(|(_, parts)| {
        let score = if v.by_cpu {
            (parts.iter().filter_map(|p| p.cpu).sum::<f64>() * 100.0) as u64
        } else {
            parts.iter().map(|p| p.bytes).sum()
        };
        (if v.ascending { score } else { u64::MAX - score }, parts[0].pid)
    });
    let mut list = col().w_full().child(heading(app));
    if rows.is_empty() {
        let message = if monitor.entries.is_empty() {
            "No process readings available"
        } else {
            "No matching processes"
        };
        return list.child(
            rows::line("empty").child(rows::note(t(app, message, &[]), app.colors.text_muted)),
        );
    }
    let largest = rows
        .iter()
        .map(|(_, parts)| parts.iter().map(|p| p.bytes).sum::<u64>())
        .max()
        .unwrap_or_default();
    for (key, parts) in rows {
        let group = &parts[0].group;
        list = list.child(el().w_full().h(1.0).fill(app.colors.hairline));
        if v.processes {
            list = list.child(process_row(app, parts[0], narrow, false));
            continue;
        }
        let name = group_name(app, thread, group);
        let expanded = v.expanded.as_ref() == Some(&key);
        let chevron = if expanded { Icon::ChevronDown } else { Icon::ChevronRight };
        let mut line = row()
            .w_full()
            .px(12.0)
            .min_h(40.0)
            .py(7.0)
            .radius(6.0)
            .items_center()
            .expanded(expanded)
            .child(icon(chevron, 14.0).color(app.colors.text_muted));
        if !narrow {
            line = line.child(el().w(6.0)).child(group.owner.mark(app));
        }
        let title = if narrow {
            text(name.clone())
                .font(font::SMALL_MEDIUM)
                .color(app.colors.text_prose)
                .wrap()
                .min_w(0.0)
                .grow(1.0)
                .shrink()
        } else {
            rows::name(app, &name).help_when_truncated(name.clone())
        };
        line = line.child(el().w(6.0)).child(title);
        if !narrow {
            let record = group
                .thread
                .as_ref()
                .and_then(|id| app.get::<Store>().shell(&thread.environment)?.thread(id));
            let status = if let Some(record) = record {
                if record.status.is_active() { "Working" } else { "Idle" }
            } else if group.shared {
                "Shared"
            } else if group.owner == Owner::App {
                "App"
            } else {
                ""
            };
            let color =
                if status == "Working" { app.colors.success } else { app.colors.text_muted };
            let meter = el().w(72.0).h(4.0).radius(2.0).fill(app.colors.hairline).child(
                el().w_frac(
                    parts.iter().map(|p| p.bytes).sum::<u64>() as f32 / largest.max(1) as f32,
                )
                .min_w(2.0)
                .h_full()
                .radius(2.0)
                .fill(group.owner.color(app)),
            );
            line =
                line.child(el().w(82.0).child(rows::note(t(app, status, &[]), color))).child(meter);
        }
        let line = numbers(app, line, &parts);
        let clicked = key;
        list = list.child(rows::pressable(app, line, name, move |app: &mut App, tx: &mut Tx| {
            view(app).expanded = (!expanded).then(|| clicked.clone());
            tx.animated();
        }));
        if expanded {
            for p in parts {
                list = list.child(process_row(app, p, narrow, true));
            }
            if let Some(id) = &group.thread {
                let target =
                    ThreadRef { thread: id.clone(), environment: thread.environment.clone() };
                if app.get::<Store>().thread(&target).is_some() {
                    let jump = Button::new(t(app, "Open thread", &[]))
                        .ghost()
                        .size(ButtonSize::Compact)
                        .trail(Icon::ArrowUpRight)
                        .on_press(move |app, tx| {
                            t3_ui::close(app, tx, KEY);
                            app.emit(tx, intent::Navigate(Route::Thread(target.clone())));
                        });
                    list = list.child(row().pl(22.0).pb(6.0).child(jump.build(app)));
                }
            }
        }
    }
    list
}

pub(crate) fn dialog(app: &App, cx: &Cx<App>, thread: &ThreadRef) {
    if !enabled(app) {
        return;
    }
    Dialog::new(KEY, t(app, "Task Manager", &[])).width(790.0).build(app, |dialog| {
        let narrow = cx.window_width() < 670.0;
        let entries = &state(app).memory.entries;
        dialog
            .child(summary(app, entries, narrow))
            .child(tools(app, narrow))
            .child(table(app, thread, narrow))
    });
}
