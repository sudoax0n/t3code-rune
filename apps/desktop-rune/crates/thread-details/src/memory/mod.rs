//! Local thread details and the task manager share one sampler while the block is mounted.
mod manager;
mod process;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{El, Shape, TextStyle, Tx, col, el, row, text};
use t3_backend::{self as backend, LOCAL};
use t3_core::{App, Route, ThreadRef};
use t3_prefs::{client, server, t, tr};
use t3_store::Store;
use t3_ui::{Icon, after, icon};

use crate::row as rows;
use crate::state::{Details, state};
use process::{Baseline, Entry, Owner};

pub(crate) use manager::dialog;

#[derive(Default)]
pub(crate) struct Monitor {
    session: Option<Arc<ThreadRef>>,
    entries: Vec<Entry>,
    history: VecDeque<(Instant, u64)>,
    totals: VecDeque<(Instant, u64)>,
    ready: bool,
    manager: manager::View,
}

pub(crate) fn enabled(app: &App) -> bool {
    client::settings(app).task_manager_enabled
        && matches!(&app.route, Route::Thread(thread) if local_pid(app, thread).is_some())
}

fn local_pid(app: &App, thread: &ThreadRef) -> Option<u32> {
    let local = backend::connection(app, LOCAL)?;
    if local.environment.as_ref()? != &thread.environment {
        return None;
    }
    backend::server(app, LOCAL)?.pid
}

fn current(app: &App, session: &Arc<ThreadRef>) -> bool {
    state(app).memory.session.as_ref().is_some_and(|active| Arc::ptr_eq(active, session))
}

fn sample(app: &mut App, session: Arc<ThreadRef>, previous: Baseline) {
    if !current(app, &session) || !enabled(app) {
        return;
    }
    let Some(server) = local_pid(app, &session) else { return };
    let Some(handle) = app.handle.clone() else { return };
    if handle.is_minimized() == Some(true) {
        after(app, Duration::from_secs(5), move |app, _| sample(app, session, previous));
        return;
    }
    let window = app.window().cloned();
    let _ = rune::task::spawn_background("thread-memory", move || {
        let result = process::read(server, previous);
        handle.update(move |app: &mut App, tx: &mut Tx| {
            app.within(window.as_ref(), |app| {
                if !current(app, &session) || !enabled(app) {
                    return;
                }
                let monitor = &mut app.get_mut::<Details>().memory;
                let (entries, baseline) = result.unwrap_or_default();
                let wait = if monitor.ready { 5 } else { 1 };
                monitor.ready = true;
                monitor.entries = entries;
                let bytes =
                    monitor.entries.iter().filter(|p| belongs(p, &session)).map(|p| p.bytes).sum();
                let now = Instant::now();
                record(&mut monitor.history, now, bytes);
                record(&mut monitor.totals, now, monitor.entries.iter().map(|p| p.bytes).sum());
                tx.animated();
                after(app, Duration::from_secs(wait), move |app, _| sample(app, session, baseline));
            });
        });
    });
}

fn belongs(entry: &Entry, thread: &ThreadRef) -> bool {
    entry.group.thread.as_ref() == Some(&thread.thread)
}

fn cpu(entries: &[&Entry]) -> String {
    match entries.iter().map(|p| p.cpu).sum::<Option<f64>>() {
        Some(percent) => format!("{percent:.1}%"),
        None => "…".into(),
    }
}

fn record(history: &mut VecDeque<(Instant, u64)>, now: Instant, bytes: u64) {
    if bytes == 0 {
        history.clear();
        return;
    }
    history.retain(|(at, _)| now.duration_since(*at).as_secs() < 300);
    history.push_back((now, bytes));
}

fn chart(app: &App, history: &VecDeque<(Instant, u64)>) -> El {
    let c = &app.colors;
    let peak = history.iter().map(|(_, bytes)| *bytes).max().unwrap_or_default();
    let start = history[0].0;
    let seconds = history.back().unwrap().0.duration_since(start).as_secs_f32();
    let label = t3_prefs::t!(app, "Peak {memory}", memory = tr(app).bytes(peak));
    let span = if seconds < 60.0 {
        t3_prefs::t!(app, "Last {seconds}s", seconds = seconds.round() as i64)
    } else {
        format!("{}m {:02}s", seconds as u64 / 60, seconds as u64 % 60)
    };
    let labels = row()
        .w_full()
        .child(rows::note(span, c.text_muted))
        .child(el().grow(1.0))
        .child(rows::note(label, c.text_muted));
    let points: Vec<_> = history
        .iter()
        .map(|(at, bytes)| {
            [
                at.duration_since(start).as_secs_f32() / seconds * 242.0,
                42.0 - *bytes as f32 / peak as f32 * 38.0,
            ]
        })
        .collect();
    let mut area = points.clone();
    area.extend([[242.0, 42.0], [0.0, 42.0]]);
    let shape = Shape::new().fill(area, c.accent.alpha(0.13)).stroke(points, 1.6, c.accent);
    col().w_full().px(10.0).py(6.0).gap(5.0).child(labels).child(el().w_full().h(42.0).shape(shape))
}

pub(crate) fn card(app: &App, thread: &ThreadRef) -> El {
    let c = &app.colors;
    let monitor = &state(app).memory;
    let linked: Vec<_> = monitor.entries.iter().filter(|p| belongs(p, thread)).collect();
    let total: u64 = linked.iter().map(|p| p.bytes).sum();
    let mut body = Vec::new();
    if linked.is_empty() {
        let message = if !monitor.ready {
            "Reading processes…"
        } else if monitor.entries.is_empty() {
            "Memory unavailable"
        } else {
            "No linked processes"
        };
        body.push(rows::line("memory-empty").child(rows::note(t(app, message, &[]), c.text_muted)));
    } else {
        let amount = text(tr(app).bytes(total)).font(TextStyle::new(23.0, 550.0)).color(c.text);
        body.push(
            rows::line("memory-total")
                .child(amount)
                .child(el().grow(1.0))
                .child(rows::note(format!("CPU {}", cpu(&linked)), c.text_muted)),
        );
        if monitor.history.len() >= 2 {
            body.push(chart(app, &monitor.history));
        }
        for p in linked.iter().take(4) {
            let meter = el().w(30.0).h(4.0).radius(2.0).fill(c.hairline).child(
                el().w_frac(p.bytes as f32 / total.max(1) as f32)
                    .min_w(2.0)
                    .h(4.0)
                    .radius(2.0)
                    .fill(c.accent),
            );
            body.push(
                rows::line(format!("memory-{}", p.pid))
                    .h(26.0)
                    .child(meter)
                    .child(rows::name(app, p.name.clone()))
                    .child(rows::note(tr(app).bytes(p.bytes), c.text_prose)),
            );
        }
        if linked.len() > 4 {
            let more = if linked.len() == 5 {
                t(app, "1 more process", &[])
            } else {
                t3_prefs::t!(app, "{count} more processes", count = (linked.len() - 4) as i64)
            };
            body.push(rows::line("memory-rest").child(rows::note(more, c.text_muted)));
        }
    }
    let shared: u64 = monitor
        .entries
        .iter()
        .filter(|p| p.group.shared && p.group.owner == Owner::Codex)
        .map(|p| p.bytes)
        .sum();
    let codex = app.get::<Store>().thread(thread).is_some_and(|record| {
        let instance = &record.model_selection.instance_id;
        server::provider(app, &thread.environment, instance).map_or(&**instance, |p| &p.driver)
            == "codex"
    });
    if shared > 0 && codex {
        body.push(
            rows::line("memory-shared")
                .child(rows::name(app, t(app, "Shared Codex", &[])))
                .child(rows::note(tr(app).bytes(shared), c.text_muted))
                .help(t(app, "Excluded from this thread’s memory.", &[])),
        );
    }
    let label = t(app, "View in Task Manager", &[]);
    let button = rows::line("open-task-manager")
        .child(rows::name(app, &label))
        .child(icon(Icon::ArrowUpRight, 14.0).color(c.text_muted));
    body.push(rows::pressable(app, button, label, manager::open));
    let thread = thread.clone();
    let id = thread.clone();
    rows::section(app, &t(app, "Thread memory", &[]), vec![], body)
        .key(format!("memory-{}/{}", id.environment, id.thread))
        .on_mount(move |app: &mut App, _: &mut Tx| {
            let session = Arc::new(thread.clone());
            app.get_mut::<Details>().memory =
                Monitor { session: Some(session.clone()), ..Monitor::default() };
            sample(app, session, Baseline::default());
        })
        .on_unmount(move |app: &mut App, tx: &mut Tx| {
            if state(app).memory.session.as_deref() == Some(&id) {
                app.get_mut::<Details>().memory = Monitor::default();
                t3_ui::close(app, tx, manager::KEY);
            }
        })
}
