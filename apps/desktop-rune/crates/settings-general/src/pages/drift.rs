//! Drift: Computer Use you talk to, from a shortcut anywhere on the desktop.

use rune::{Cx, El, Key, KeyEvent, Tx, col, row, text};
use serde::Deserialize;
use serde_json::json;
use t3_core::intent::{
    Connected, Disconnected, DriftShortcutTaken, ModalChanged, RecordingDriftShortcut,
};
use t3_core::{App, EnvironmentId, Route, Slot};
use t3_prefs::types::KeyShortcut;
use t3_prefs::{client, keys, server, t};
use t3_rpc::{StreamEvent, Subscription};
use t3_ui::{Button, ButtonKind, ButtonSize, font};

use super::{nested, page};
use crate::jump;
use crate::models::ModelSelect;
use crate::rows::{device, device_toggle, field, named, section};

const PAGE: Route = Route::Settings("drift");
const RECORDER: &str = "drift-shortcut-record";

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComputerUse {
    supported: bool,
    installed: Option<bool>,
    accessibility: Option<bool>,
    screen_recording: Option<bool>,
}

#[derive(Deserialize)]
struct Request {
    said: String,
    reply: Option<String>,
    status: String,
}

#[derive(Default)]
struct Drift {
    /// None until this computer's server answered.
    computer_use: Option<ComputerUse>,
    /// Newest last, as the server sends them.
    recent: Vec<Request>,
    live: Option<Subscription>,
    home: Option<EnvironmentId>,
    recording: bool,
}

pub fn register(app: &mut App) {
    app.insert(Drift::default());
    // Pressing the shortcut being recorded must not run it.
    keys::suspend(app, |app, tx| app.get::<Drift>().recording && tx.focus_within(RECORDER));
    app.on::<ModalChanged>(|app, tx, ModalChanged(route)| {
        set_recording(app, tx, false);
        *app.get_mut::<Drift>() = Drift::default();
        if *route == Some(PAGE) {
            follow(app, tx);
        }
    });
    app.on::<server::ServerConfigChanged>(|app, tx, _| follow(app, tx));
    app.on::<server::ServerSettingsChanged>(|app, tx, _| follow(app, tx));
    app.on::<keys::KeybindingsChanged>(|app, tx, _| follow(app, tx));
    app.on::<Connected>(|app, tx, _| follow(app, tx));
    app.on::<Disconnected>(|app, tx, _| follow(app, tx));
    app.command("drift-check-computer-use", |app, _| {
        if let Some(here) = app.get::<Drift>().home.clone() {
            check(app, &here);
        }
    });
}

fn follow(app: &mut App, tx: &mut Tx) {
    #[derive(Deserialize)]
    struct State {
        recent: Vec<Request>,
    }
    if !app.shows(&PAGE) {
        return;
    }
    let home = server::primary_environment(app).filter(|id| server::has_computer_use(app, id));
    if home == app.get::<Drift>().home {
        return;
    }
    set_recording(app, tx, false);
    *app.get_mut::<Drift>() = Drift { home: home.clone(), ..Drift::default() };
    let Some(here) = home else {
        app.close_modal(tx);
        return;
    };
    check(app, &here);
    let from = here.clone();
    let on = move |app: &mut App, tx: &mut Tx, event: StreamEvent| {
        if app.get::<Drift>().home.as_ref() != Some(&from) {
            return;
        }
        let StreamEvent::Values(values) = event else { return };
        if let Some(Ok(state)) = values.into_iter().last().map(serde_json::from_value::<State>) {
            app.get_mut::<Drift>().recent = state.recent;
            tx.animated();
        }
    };
    let live = app.subscribe(&here, "drift.subscribe", json!({}), on);
    app.get_mut::<Drift>().live = live;
}

fn check(app: &App, here: &EnvironmentId) {
    let from = here.clone();
    app.call(here, "computerUse.status", json!({}), move |app, tx, reply| {
        if app.get::<Drift>().home.as_ref() == Some(&from) {
            app.get_mut::<Drift>().computer_use =
                reply.ok().and_then(|status| serde_json::from_value(status).ok());
            tx.animated();
        }
    });
}

pub fn view(app: &App, cx: &mut Cx<App>) -> El {
    if !crate::index::has_section(app, "drift") {
        return rune::el();
    }
    let on = client::settings(app).drift_enabled;
    let state = app.get::<Drift>();
    let supported = state.computer_use.as_ref().is_none_or(|status| status.supported);
    let about = if supported {
        "Press the shortcut, then just talk. Drift listens and works on your Mac with Computer Use until you press it again."
    } else {
        "Drift works through Computer Use, which runs only on a Mac."
    };
    let switch = device_toggle(app, "drift", field!(drift_enabled), !supported)
        .description(t(app, about, &[]))
        .build(app);
    let mut rows = vec![switch];
    if on && supported {
        let below = [shortcut(app), computer_use(app, cx), voice(app), model(app)];
        rows.extend(below.map(|setting| nested(app, setting)));
    }
    let mut sections = vec![section(app, "", rows)];
    if on && supported {
        sections.push(super::pet::microphone_section(app, "Lets Drift hear you."));
    }
    if on && !state.recent.is_empty() {
        let recent = state.recent.iter().rev().map(|request| said(app, request));
        sections.push(section(app, "Recent", recent));
    }
    page(sections)
}

pub(super) fn stored(chord: &KeyEvent, tx: &Tx) -> Option<KeyShortcut> {
    let mods = chord.mods;
    if !(mods.cmd || mods.ctrl || mods.alt || mods.shift || mods.logo) {
        // Without a modifier it would take that key from every app.
        return None;
    }
    let written = keys::wire_text(&keys::recorded(chord, tx)?)?;
    let mut shortcut = KeyShortcut::default();
    let (held, key) = match written.strip_suffix("++") {
        Some(held) => (held, "+"),
        None => written.rsplit_once('+')?,
    };
    shortcut.key = if key == "space" { " ".into() } else { key.into() };
    for held in held.split('+') {
        match held {
            "mod" => shortcut.mod_key = true,
            "ctrl" => shortcut.ctrl_key = true,
            "meta" | "cmd" => shortcut.meta_key = true,
            "alt" => shortcut.alt_key = true,
            "shift" => shortcut.shift_key = true,
            _ => return None,
        }
    }
    Some(shortcut)
}

fn set_recording(app: &mut App, tx: &mut Tx, on: bool) {
    if app.get::<Drift>().recording != on {
        app.get_mut::<Drift>().recording = on;
        app.emit(tx, RecordingDriftShortcut(on));
    }
}

fn record(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if !app.get::<Drift>().recording || matches!(event.key, Key::Tab) {
        return false;
    }
    if matches!(event.key, Key::Escape) {
        set_recording(app, tx, false);
    } else if let Some(shortcut) = stored(event, tx) {
        client::update(app, tx, |settings| settings.drift_shortcut = shortcut);
        set_recording(app, tx, false);
    }
    tx.animated();
    true
}

fn shortcut(app: &App) -> El {
    let recording = app.get::<Drift>().recording;
    let saved = client::settings(app).drift_shortcut.chord();
    let label = match saved {
        _ if recording => t(app, "Press shortcut…", &[]),
        Some(chord) => chord.label_on(rune::KeyPlatform::current()),
        None => String::new(),
    };
    let kind = if recording { ButtonKind::Secondary } else { ButtonKind::Outline };
    let button = Button::new(label)
        .key(RECORDER)
        .kind(kind)
        .size(ButtonSize::Sm)
        .tooltip(t(app, "Change Drift's shortcut", &[]))
        .on_press(|app, tx| {
            set_recording(app, tx, true);
            tx.focus(RECORDER, false);
            tx.animated();
        })
        .build(app)
        .on_key(record)
        .on_focus_lost(|app: &mut App, tx: &mut Tx| {
            set_recording(app, tx, false);
            tx.animated();
        });
    let conflict = app.try_get::<DriftShortcutTaken>().is_some_and(|taken| taken.0);
    let words = if conflict && !recording {
        "Another app uses this shortcut. Choose another."
    } else {
        "Turns Drift on and off."
    };
    device(app, "drift-shortcut", field!(drift_shortcut))
        .description(t(app, words, &[]))
        .control(button)
        .build(app)
}

fn computer_use(app: &App, cx: &mut Cx<App>) -> El {
    let status = app.get::<Drift>().computer_use.as_ref();
    let ready = status.is_some_and(|status| {
        [status.installed, status.accessibility, status.screen_recording] == [Some(true); 3]
    });
    let row = named(app, "drift-computer-use");
    if !ready {
        let setup = app.slot(&Slot::Settings("drift-setup"), cx).unwrap_or_else(rune::el);
        return row.control(setup).build(app);
    }
    let ready = text(t(app, "Ready", &[])).font(font::SMALL).color(app.colors.text_muted);
    row.control(ready).build(app)
}

fn voice(app: &App) -> El {
    let change = Button::new(t(app, "Change", &[]))
        .key("drift-voice-change")
        .kind(ButtonKind::Outline)
        .size(ButtonSize::Sm)
        .on_press(|app, tx| {
            jump::open_setting(app, tx, "voice-transcription-destination");
        });
    named(app, "drift-voice").control(change.build(app)).build(app)
}

fn model(app: &App) -> El {
    let here: Vec<_> = server::primary_environment(app).into_iter().collect();
    let saved = client::settings(app).drift_model_selection.clone();
    let shown = saved.or_else(|| crate::models::automatic(app, here.first()?));
    let select = ModelSelect::new("drift-model", &here, shown, |app, model, tx| {
        client::update(app, tx, |settings| settings.drift_model_selection = Some(model));
    });
    device(app, "drift-model", field!(drift_model_selection)).control(select.build(app)).build(app)
}

fn said(app: &App, request: &Request) -> El {
    let c = &app.colors;
    let status = match request.status.as_str() {
        "working" => Some("Working"),
        "stopped" => Some("Stopped"),
        "failed" => Some("Failed"),
        "ignored" => Some("Not for Drift"),
        _ => None,
    };
    let small = |words: String| text(words).font(font::SMALL).color(c.text_muted);
    let words = text(&request.said).font(font::BODY).color(c.text).wrap().grow(1.0).min_w(0.0);
    let line = row().w_full().gap(8.0).child(words);
    let line = line.children(status.map(|status| small(t(app, status, &[]))));
    let reply = request.reply.clone().map(|reply| small(reply).wrap());
    col().w_full().px(16.0).py(10.0).gap(2.0).child(line).children(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_the_primary_mac_clears_status_and_recent_requests() {
        let mut app = App::default();
        app.modal = Some(PAGE);
        app.insert(Drift {
            home: Some("old-mac".into()),
            computer_use: Some(ComputerUse { supported: true, ..Default::default() }),
            recent: vec![Request { said: "private".into(), reply: None, status: "working".into() }],
            ..Drift::default()
        });
        follow(&mut app, &mut Tx::default());
        let state = app.get::<Drift>();
        assert!(state.home.is_none() && state.live.is_none());
        assert!(state.computer_use.is_none() && state.recent.is_empty());
        assert!(!crate::index::has_section(&app, "drift"));
        assert!(!app.shows(&PAGE));
    }
}
