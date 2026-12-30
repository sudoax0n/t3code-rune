//! What will be updated, what is skipped and why, and how many threads stop for it.

use rune::{Cx, El, GridTrack, TextStyle, Tx, col, el, row, text};
use t3_core::App;
use t3_desktop::{UpdateStatus, release_notes, updates};
use t3_prefs::{t, t_in};
use t3_ui::{Button, Dialog, close, disclosure_chevron, font, link, motion};

use crate::plan::{Part, Plan, Row};
use crate::{State, run};

pub const KEY: &str = "update-everything";

pub fn view(app: &App, _: &mut Cx<App>) -> El {
    if t3_ui::is_open(app, KEY) {
        draw(app);
    }
    el().absolute(0.0, 0.0).size(0.0, 0.0)
}

fn draw(app: &App) {
    let plan = crate::plan(app);
    let count = plan.updated().count();
    let is_checking =
        t3_settings_providers::is_checking(app) || updates(app).status == UpdateStatus::Checking;
    let title = match count {
        0 if is_checking => t(app, "Checking for updates…", &[]),
        0 if plan.skipped().next().is_some() => t(app, "Nothing to update", &[]),
        0 => t(app, "Up to date", &[]),
        _ => {
            let words =
                "{count, plural, one {Update {count} machine?} other {Update {count} machines?}}";
            t(app, words, &[("count", count.into())])
        }
    };
    let mut dialog = Dialog::new(KEY, title).alert().width(576.0);
    if count > 0 {
        dialog = dialog.description(description(app, &plan, is_checking));
    }
    dialog.build(app, |mut dialog| {
        let own = updates(app);
        if let (UpdateStatus::Manual, Some(version)) = (own.status, &own.version) {
            let words = "Update T3 Code Rune to {version} manually on this machine.";
            let words = t(app, words, &[("version", version.into())]);
            dialog = dialog.child(text(words).font(font::ROW).color(app.colors.text_muted).wrap());
            if let Some(page) = own.page() {
                dialog = dialog.child(link(app, &t(app, "Open downloads", &[]), page));
            }
        }
        if count > 0 {
            dialog = dialog.child(table(app, &plan));
        }
        if let Some(skipped) = skipped(app, &plan) {
            dialog = dialog.child(skipped);
        }
        if plan.app.is_some() || own.status == UpdateStatus::Manual {
            if let Some(error) = &own.message {
                dialog = dialog
                    .child(text(error).font(font::ROW).color(app.colors.error).wrap_anywhere());
            }
            dialog = dialog.scroll_body(440.0).child(release_notes(app));
        }
        let cancel = Button::new(t(app, "Cancel", &[]))
            .key("update-everything-cancel")
            .autofocus()
            .on_press(|app, tx| close(app, tx, KEY));
        let offered = plan.app.clone();
        let update = Button::new(t_in(app, "verb, confirms the update", "Update", &[]))
            .key("update-everything-confirm")
            .primary()
            .disabled(count == 0 || (offered.is_some() && own.status == UpdateStatus::Checking))
            .on_press(move |app, tx| confirm(app, tx, offered.as_deref()));
        if let Some(words) = running(app, &plan) {
            let words = text(words).font(font::ROW).color(app.colors.text_muted);
            dialog = dialog.footer_lead(words.wrap().shrink());
        }
        dialog.action(cancel).action(update)
    });
}

fn confirm(app: &mut App, tx: &mut Tx, offered: Option<&str>) {
    // Never add or substitute a release between drawing the button and handling the press.
    if (offered.is_some() && updates(app).status == UpdateStatus::Checking)
        || crate::app_version(app).as_deref() != offered
    {
        return;
    }
    close(app, tx, KEY);
    run::begin(app, tx, crate::plan(app));
}

/// The versions things move to. This app has releases of its own, so servers have another one.
fn description(app: &App, plan: &Plan, is_checking: bool) -> String {
    let own = plan.app.as_ref().map(|version| format!("T3 Code Rune {version}"));
    let servers = plan.updates_servers().then(|| {
        let version = t3_server_updates::target(app);
        t(app, "Servers to {version}", &[("version", version.into())])
    });
    let count = plan.counts().providers;
    let providers = (count > 0).then(|| {
        let words =
            "{count, plural, one {{count} provider update} other {{count} provider updates}}";
        t(app, words, &[("count", count.into())])
    });
    let more = is_checking.then(|| t(app, "Checking for more…", &[]));
    let parts = [own, servers, providers, more];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

fn part(app: &App, part: Part) -> String {
    let words = match part {
        Part::ThisApp => "This app",
        Part::Server => "Server",
        Part::DesktopApp => "Desktop app",
    };
    t(app, words, &[])
}

fn table(app: &App, plan: &Plan) -> El {
    let c = &app.colors;
    let line = |cell: El, last: bool| {
        if last { cell } else { cell.border_sides([0.0, 0.0, 1.0, 0.0], c.hairline) }
    };
    let cell =
        |content: El, last: bool| line(col().min_w(0.0).py(6.0).pr(16.0).child(content), last);
    let words = |words: String, style: TextStyle, ink| text(words).font(style).color(ink);
    let heads =
        [t(app, "Machine", &[]), "T3 Code".to_owned(), t(app, "Providers", &[]), String::new()];
    let heads = heads.map(|head| cell(words(head, font::SMALL, c.text_muted), false));
    let rows: Vec<&Row> = plan.updated().collect();
    let count = rows.len();
    let cells = rows.into_iter().enumerate().flat_map(|(at, row)| {
        let last = at + 1 == count;
        let name = row.label.clone().unwrap_or_else(|| t(app, "This app", &[]));
        let name = words(name, font::ROW, c.text).truncate_middle().max_w(128.0);
        let what = col().children(match (row.part, &row.skip) {
            (Some(which), _) => Some(words(part(app, which), font::ROW, c.text)),
            (None, Some(_)) => Some(words(t(app, "Skipped", &[]), font::ROW, c.text_muted)),
            (None, None) => None,
        });
        let is_last = (row.part == Some(Part::ThisApp))
            .then(|| words(t(app, "restarts last", &[]), font::SMALL, c.text_muted));
        let providers = words(row.providers.join(", "), font::ROW, c.text).wrap();
        let running = (row.running > 0).then(|| {
            let source = "{count, plural, one {{count} running} other {{count} running}}";
            let source = t(app, source, &[("count", row.running.into())]);
            words(source, font::ROW, c.attention)
        });
        [
            cell(name, last),
            cell(what.children(is_last), last),
            cell(providers, last),
            cell(col().items_end().children(running), last).pr(0.0),
        ]
    });
    el().w_full()
        .role("table")
        .grid_columns(&[
            GridTrack::auto(),
            GridTrack::auto(),
            GridTrack::fr(1.0),
            GridTrack::auto(),
        ])
        .children(heads)
        .children(cells)
}

fn skipped(app: &App, plan: &Plan) -> Option<El> {
    let c = &app.colors;
    let skipped: Vec<_> = plan.skipped().collect();
    if skipped.is_empty() {
        return None;
    }
    let is_open = app.get::<State>().shows_skipped;
    let title = "{count, plural, one {{count} skipped} other {{count} skipped}}";
    let title = t(app, title, &[("count", skipped.len().into())]);
    let toggle = row()
        .key("update-everything-skipped")
        .gap(4.0)
        .items_center()
        .radius(4.0)
        .role("button")
        .label(title.clone())
        .expanded(is_open)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 2.0, c.focus)
        .hover_group()
        .on_press(|app: &mut App, tx: &mut Tx| {
            let state = app.get_mut::<State>();
            state.shows_skipped = !state.shows_skipped;
            tx.animated();
        })
        .child(disclosure_chevron(app, is_open, 14.0))
        .child(text(title).font(font::SMALL).color(c.text_muted).group_color(c.text));
    let cells = skipped.into_iter().flat_map(|(row, why)| {
        let words = |words: String| text(words).font(font::SMALL).color(c.text_muted);
        let name = row.label.clone().unwrap_or_default();
        [
            words(name).truncate_middle().max_w(128.0),
            words(crate::words::skip(app, why)).wrap_anywhere().min_w(0.0),
        ]
    });
    let list = el()
        .w_full()
        .pt(6.0)
        .pl(18.0)
        .grid_columns(&[GridTrack::auto(), GridTrack::fr(1.0)])
        .gaps(2.0, 12.0)
        .children(cells);
    let list = motion::expand("update-everything-skipped-list", is_open, list);
    Some(col().w_full().items_start().child(toggle).child(list))
}

fn running(app: &App, plan: &Plan) -> Option<String> {
    let (running, continuing) = plan.running();
    if running == 0 {
        return None;
    }
    let count = |source, count: usize| t(app, source, &[("count", count.into())]);
    if running == continuing {
        let words = "{count, plural, one {{count} running thread will be interrupted and can resume after the restart.} other {{count} running threads will be interrupted and can resume after the restart.}}";
        return Some(count(words, running));
    }
    let words = "{count, plural, one {{count} running thread will be interrupted.} other {{count} running threads will be interrupted.}}";
    let stops = count(words, running);
    if continuing == 0 {
        return Some(stops);
    }
    let words = "{count, plural, one {{count} can resume after the restart.} other {{count} can resume after the restart.}}";
    Some(format!("{stops} {}", count(words, continuing)))
}

#[test]
fn a_recheck_cannot_add_or_replace_the_reviewed_release() {
    let (mut app, tx) = (App::default(), &mut Tx::default());
    t3_ui::register(&mut app);
    t3_desktop::register(&mut app);
    t3_ui::open(&mut app, tx, KEY);
    t3_desktop::pretend_update(&mut app, tx, UpdateStatus::Checking, "0.1.15", 0);
    confirm(&mut app, tx, Some("0.1.15"));
    assert!(t3_ui::is_open(&app, KEY));
    t3_desktop::pretend_update(&mut app, tx, UpdateStatus::Available, "0.1.16", 0);
    for previous in [None, Some("0.1.15")] {
        confirm(&mut app, tx, previous);
        assert!(t3_ui::is_open(&app, KEY));
        assert_eq!(updates(&app).status, UpdateStatus::Available);
    }
}
