//! The line above the sidebar's footer while a run is on its way, and what it opens: every machine
//! and how far it is.

use rune::{El, LiveRegion, Tx, col, row, text};
use rune_kit::Placement;
use t3_core::App;
use t3_desktop::{UpdateStatus, updates};
use t3_prefs::{Arg, now_ms, t};
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, Popover, font, icon, text_button};

use crate::progress::{Capsule, Local, Phase, Row, Run, Status, seconds_until};
use crate::{run, words};

type Action = (&'static str, fn(&mut App, &mut Tx));

pub fn view(app: &App, state: &Run) -> El {
    let c = &app.colors;
    let now = now_ms();
    let capsule = state.capsule(|id| run::stage(app, id), now);
    let action = action(&capsule);
    let (mark, tint, fill, ink) = match &capsule {
        Capsule::Failed { .. } => (Icon::TriangleAlert, c.error, c.error.alpha(0.12), c.error),
        Capsule::Slow { .. } => (Icon::Download, c.attention, c.attention.alpha(0.12), c.text),
        _ => (Icon::Download, c.text_muted, c.raised, c.text),
    };
    let label = label(app, &capsule);
    let slow = match &capsule {
        Capsule::Slow { status, elapsed, .. } => {
            Some((words::status(app, *status), words::elapsed(app, *elapsed)))
        }
        _ => None,
    };
    let spoken = match &slow {
        Some((status, elapsed)) => format!("{label} {status} {elapsed}"),
        None => label.clone(),
    };
    let style = font::TINY_MEDIUM.features("'tnum' 1");
    let trigger = row()
        .grow(1.0)
        .w(0.0)
        .h_full()
        .pl(10.0)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .role("button")
        .label(spoken)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, -1.5, c.focus)
        .hover_fill(c.hover())
        .child(icon(mark, 14.0).color(tint))
        .child(text(label).font(style).color(ink).truncate().shrink())
        .children(slow.map(|(_, elapsed)| text(elapsed).font(style).color(c.attention)));
    let trigger = Popover::new("update-run")
        .placement(Placement::TopStart)
        .width(256.0)
        .padding(12.0)
        .build(app, trigger, || details(app, state, action, now));
    let button = action.map(|(words, press)| {
        row().pr(10.0).child(text_button(app, "update-run-action", t(app, words, &[]), press))
    });
    row()
        .key("sidebar-update-run")
        .w_full()
        .h(32.0)
        .center_y()
        .radius(8.0)
        .fill(fill)
        .live_region(LiveRegion::Polite)
        .child(trigger)
        .children(button)
}

fn label(app: &App, capsule: &Capsule) -> String {
    match capsule {
        Capsule::Countdown(seconds) => {
            t(app, "Restart in {seconds}s", &[("seconds", (*seconds).into())])
        }
        Capsule::Installing => t(app, "Restarting…", &[]),
        Capsule::Slow { label, .. } => label.clone(),
        Capsule::Progress { done, total } => {
            let args = [("done", (*done).into()), ("total", (*total).into())];
            t(app, "{done} of {total} updated", &args)
        }
        Capsule::Downloading => match percent(app) {
            Some(percent) => t(app, "Downloading {percent}%", &[("percent", percent)]),
            None => t(app, "Downloading", &[]),
        },
        Capsule::Failed { labels, .. } => match labels.as_slice() {
            [machine] => t(app, "{machine} failed", &[("machine", machine.into())]),
            all => {
                let words = "{count, plural, one {{count} failed} other {{count} failed}}";
                t(app, words, &[("count", all.len().into())])
            }
        },
    }
}

fn percent(app: &App) -> Option<Arg<'static>> {
    let updates = updates(app);
    (updates.status == UpdateStatus::Downloading).then(|| updates.percent_label())
}

fn action(capsule: &Capsule) -> Option<Action> {
    match capsule {
        Capsule::Countdown(_) => Some(("Later", run::postpone)),
        Capsule::Failed { can_retry: true, .. } => Some(("Retry", run::retry)),
        Capsule::Failed { .. } => Some(("Dismiss", run::dismiss)),
        _ => None,
    }
}

fn details(app: &App, state: &Run, action: Option<Action>, now: i64) -> El {
    let c = &app.colors;
    let line = |name: String, end: El| {
        let name = text(name).font(font::SMALL).color(c.text).truncate().shrink();
        row().w_full().min_h(20.0).gap(12.0).items_center().justify_between().child(name).child(end)
    };
    let quiet =
        |words: String| text(words).font(font::SMALL.features("'tnum' 1")).color(c.text_muted);
    let own = || t(app, "This app", &[]);
    let local = match state.local {
        Local::None if updates(app).status == UpdateStatus::Ready => {
            let restart = Button::new(t(app, "Restart to update", &[]))
                .key("update-run-restart")
                .size(ButtonSize::Xs)
                .on_press(run::install);
            Some(line(own(), restart.build(app)))
        }
        Local::None => None,
        _ => Some(line(own(), quiet(local(app, state, now)))),
    };
    let machine = |row: &Row| {
        let status = row.status(run::stage(app, &row.id));
        let mut words = words::status(app, status);
        if status.is_active() {
            words = format!("{words} {}", words::elapsed(app, now - row.started_at));
        }
        let end = quiet(words);
        let end = if status == Status::Failed { end.color(c.error) } else { end };
        let failure = row.result.clone().and_then(Result::err);
        let failure = failure.map(|why| quiet(why).wrap_anywhere().selectable(true));
        col().key(row.id.to_string()).w_full().child(line(row.label.clone(), end)).children(failure)
    };
    let buttons = action.map(|(words, press)| {
        let small =
            |words: &str, kind| Button::new(t(app, words, &[])).size(ButtonSize::Xs).kind(kind);
        let can_dismiss = words == "Retry" && state.local == Local::None;
        let dismiss = can_dismiss.then(|| {
            let dismiss = small("Dismiss", ButtonKind::Ghost).key("update-run-dismiss");
            dismiss.on_press(run::dismiss).build(app)
        });
        let action = small(words, ButtonKind::Outline).key("update-run-act").on_press(press);
        row().w_full().pt(4.0).gap(4.0).justify_end().child(action.build(app)).children(dismiss)
    });
    col()
        .w_full()
        .gap(4.0)
        .children(local)
        .children(state.rows.iter().map(machine))
        .children(buttons)
}

/// How far this app's own update is.
fn local(app: &App, state: &Run, now: i64) -> String {
    match state.phase {
        Phase::Countdown(at) => {
            let seconds = seconds_until(at, now);
            t(app, "restarts in {seconds}s", &[("seconds", seconds.into())])
        }
        Phase::Installing => t(app, "restarting", &[]),
        Phase::Updating => match percent(app) {
            Some(percent) => t(app, "downloading {percent}%", &[("percent", percent)]),
            None => t(app, "restarts after the servers", &[]),
        },
    }
}
