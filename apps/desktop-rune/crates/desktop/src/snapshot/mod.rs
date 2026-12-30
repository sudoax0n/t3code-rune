//! A global shortcut that takes a picture of the window you are in and puts it in the message you
//! are writing ("SnapShot" in settings).

#[cfg(target_os = "linux")]
mod niri;
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), path = "other.rs")]
mod system;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune::Tx;
use t3_core::intent::{AttachSnapshot, Navigate};
use t3_core::{App, Route, ThreadRef};
use t3_prefs::client::{self, ClientSettingsChanged, SnapShotShortcut};
use t3_prefs::client::{ModifierShortcut, ShortcutModifier};
use t3_prefs::t;
use t3_prefs::types::KeyShortcut;
use t3_ui::{Toast, toast};

use crate::shortcut::{self, GlobalShortcut};
use crate::sound::{self, Sound};
use crate::window::Window;

const KEEP: Duration = Duration::from_secs(24 * 60 * 60);
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

type Target = fn(&App) -> Option<ThreadRef>;

#[derive(Default)]
struct SnapShot {
    running: bool,
    /// The last thread that was open.
    thread: Option<ThreadRef>,
    target: Option<Target>,
    shortcut: GlobalShortcut,
    capturing: bool,
    #[cfg(any(windows, target_os = "macos"))]
    shift: Option<std::sync::mpsc::Sender<()>>,
}

/// A picture of a window, and what to call it.
struct Picture {
    png: Vec<u8>,
    name: String,
    app_name: String,
    text: Option<String>,
}

impl Picture {
    /// The server counts UTF-16 units, including for the optional flat text.
    fn source(&self) -> serde_json::Value {
        fn limited(raw: &str, mut left: usize) -> &str {
            let value = raw.trim();
            for (offset, ch) in value.char_indices() {
                if ch.len_utf16() > left {
                    return value[..offset].trim_end();
                }
                left -= ch.len_utf16();
            }
            value
        }
        let app = limited(&self.app_name, 255);
        let mut source = serde_json::json!({
            "kind": "snap-shot",
            "capturedAt": t3_store::Timestamp::now().to_iso(),
            "appName": if app.is_empty() { "Application" } else { app },
            "windowTitle": limited(&self.name, 1000),
        });
        if let Some(text) = &self.text {
            let text = limited(text, 32000);
            if !text.is_empty() {
                source["accessibleText"] = text.into();
            }
        }
        source
    }
}

pub(crate) fn register(app: &mut App) {
    app.insert(SnapShot::default());
    app.on::<Navigate>(|app, _, _| {
        if let Route::Thread(thread) = app.route.clone() {
            app.get_mut::<SnapShot>().thread = Some(thread);
        }
    });
    app.on::<ClientSettingsChanged>(|app, _, change| {
        let (before, now) = (&change.before, client::settings(app));
        if before.snap_shot_enabled != now.snap_shot_enabled
            || before.snap_shot_shortcut != now.snap_shot_shortcut
        {
            listen(app);
        }
    });
}

/// Whether this system can take a picture of another app's window.
pub fn snapshot_available() -> bool {
    system::available()
}

/// Why the shortcut does not work, for the settings page.
pub fn snapshot_problem(app: &App) -> Option<&str> {
    app.try_get::<SnapShot>()?.shortcut.problem()
}

/// Where a picture goes. Without this it is the open thread, else the last one.
pub fn set_snapshot_target(app: &mut App, target: fn(&App) -> Option<ThreadRef>) {
    app.get_mut::<SnapShot>().target = Some(target);
}

/// The system takes shortcuts only once the app runs.
pub(crate) fn start(app: &mut App) {
    app.get_mut::<SnapShot>().running = true;
    listen(app);
}

fn listen(app: &mut App) {
    if !app.get::<SnapShot>().running {
        return;
    }
    let settings = client::settings(app);
    let on = settings.snap_shot_enabled && system::available();
    let keys = if on { snapshot_keys(&settings.snap_shot_shortcut) } else { None };
    #[cfg(any(windows, target_os = "macos"))]
    {
        app.get_mut::<SnapShot>().shift = None;
        if on && keys.is_none() && !rune::is_headless() {
            listen_shift(app);
        }
    }
    let description = t(app, "Take a snapshot", &[]);
    fn find(app: &mut App) -> &mut GlobalShortcut {
        &mut app.get_mut::<SnapShot>().shortcut
    }
    shortcut::listen(app, find, "snapshot", description, keys.as_ref(), capture_window);
}

/// The desktop portal needs an ordinary chord. Use the Linux app's default there.
pub fn snapshot_keys(shortcut: &SnapShotShortcut) -> Option<KeyShortcut> {
    match shortcut {
        SnapShotShortcut::Keys(keys) => Some(keys.clone()),
        SnapShotShortcut::Modifiers(
            ModifierShortcut::BothShiftKeys
            | ModifierShortcut::ModifierPair { modifier: ShortcutModifier::Shift },
        ) => {
            if cfg!(any(target_os = "macos", windows)) {
                None
            } else {
                Some(KeyShortcut {
                    key: "2".into(),
                    ctrl_key: true,
                    shift_key: true,
                    ..Default::default()
                })
            }
        }
        SnapShotShortcut::Modifiers(_) => Some(KeyShortcut::default()),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn listen_shift(app: &mut App) {
    let Some(handle) = app.handle.clone() else { return };
    let (stop, stopped) = std::sync::mpsc::channel();
    app.get_mut::<SnapShot>().shift = Some(stop);
    // Poll only the two Shift keys. Never install a keyboard hook or collect typed keys.
    let _ = rune::task::spawn("snapshot-shift", move || {
        let mut armed = false;
        while matches!(
            stopped.recv_timeout(Duration::from_millis(40)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            match system::shifts() {
                (false, false) => armed = true,
                (true, true) if armed => {
                    armed = false;
                    handle.update(|app: &mut App, tx: &mut Tx| {
                        if app.get::<SnapShot>().shift.is_some() {
                            capture_window(app, tx);
                        }
                    });
                }
                _ => {}
            }
        }
    });
}

/// Takes a picture of the window in front, unless that is this app.
pub fn capture_window(app: &mut App, tx: &mut Tx) {
    if app.get::<SnapShot>().capturing || app.get::<Window>().focused {
        return;
    }
    let Some(handle) = app.handle.clone() else { return };
    let Some(thread) = target(app) else {
        return fail(app, tx, "Open a thread, then capture the window again.");
    };
    let settings = client::settings(app);
    let include_text = settings.snap_shot_include_accessibility;
    app.get_mut::<SnapShot>().capturing = true;
    let work = move || {
        let saved = system::capture(include_text)
            .and_then(|picture| Ok((save(&picture)?, picture.source())));
        handle.update(move |app: &mut App, tx: &mut Tx| {
            app.get_mut::<SnapShot>().capturing = false;
            match saved {
                Ok((path, mut source)) => {
                    let enabled = client::settings(app).snap_shot_enabled;
                    if !enabled || target(app).as_ref() != Some(&thread) {
                        let _ = fs::remove_file(path);
                        if enabled {
                            fail(app, tx, "The draft changed. Try the capture again.");
                        }
                        return;
                    }
                    let settings = client::settings(app);
                    if !settings.snap_shot_include_accessibility
                        && let Some(object) = source.as_object_mut()
                    {
                        object.remove("accessibleText");
                    }
                    if settings.snap_shot_play_sound {
                        sound::play(app, Sound::SnapShot(settings.snap_shot_sound));
                    }
                    crate::raise(app);
                    if !matches!(app.route, Route::Thread(_))
                        && app.get::<SnapShot>().target.and_then(|target| target(app)).is_none()
                    {
                        app.emit(tx, Navigate(Route::Thread(thread.clone())));
                    }
                    app.emit(tx, AttachSnapshot { thread, path, source });
                }
                Err(reason) => fail(app, tx, &reason),
            }
        });
    };
    if rune::task::spawn("snapshot", work).is_err() {
        app.get_mut::<SnapShot>().capturing = false;
        fail(app, tx, "Try the capture again.");
    }
}

fn fail(app: &mut App, tx: &mut Tx, reason: &str) {
    crate::raise(app);
    let title = t(app, "Snapshot failed", &[]);
    let reason = t(app, reason, &[]);
    toast(app, tx, Toast::error(title).key("snapshot").description(reason));
}

fn target(app: &App) -> Option<ThreadRef> {
    let state = app.get::<SnapShot>();
    match &app.route {
        Route::Thread(thread) => Some(thread.clone()),
        _ => state.target.and_then(|target| target(app)).or_else(|| state.thread.clone()),
    }
}

fn folder() -> PathBuf {
    t3_prefs::state_dir().join("rune-snapshots")
}

/// The picture as a file named after its window. Uploading reads it later, so old ones go a day on.
fn save(picture: &Picture) -> Result<PathBuf, String> {
    if !picture.png.starts_with(PNG) {
        return Err("Try the capture again.".into());
    }
    let dir = folder();
    let failed = |_| "The captured window could not be saved to the draft.".to_owned();
    private_folder(&dir).map_err(failed)?;
    clean(&dir);
    let taken = t3_store::Timestamp::now().0;
    let own = dir.join(taken.to_string());
    private_folder(&own).map_err(failed)?;
    let path = own.join(format!("{}.png", file_name(&picture.name)));
    fs::write(&path, &picture.png).map_err(failed)?;
    Ok(path)
}

fn private_folder(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn clean(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let age = entry.metadata().and_then(|meta| meta.modified()).map(|time| time.elapsed());
        if matches!(age, Ok(Ok(age)) if age > KEEP) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// A window title as a file name every system takes.
fn file_name(title: &str) -> String {
    let safe = |c: char| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { ' ' } else { c };
    let words: String = title.chars().map(safe).collect();
    let name = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = name.trim_matches('.').chars().take(80).collect();
    let name = name.trim();
    if name.is_empty() { "Window".into() } else { name.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_stays_within_wire_limits_and_omits_empty_text() {
        let mut picture = Picture {
            png: vec![],
            name: " Notes ".into(),
            app_name: " ".into(),
            text: Some(" ".into()),
        };
        let source = picture.source();
        assert!(source.get("accessibleText").is_none());
        assert_eq!(source["appName"], "Application");
        assert_eq!(source["windowTitle"], "Notes");
        picture.text = Some(format!("{}😀", "a".repeat(31999)));
        assert_eq!(picture.source()["accessibleText"].as_str().unwrap().len(), 31999);
    }

    #[test]
    fn a_title_becomes_a_file_name() {
        assert_eq!(file_name("main.rs - app/src: *edited*"), "main.rs - app src edited");
        assert_eq!(file_name("../.."), "Window");
        assert_eq!(file_name(" \u{7} "), "Window");
        assert_eq!(file_name(&"é".repeat(200)).chars().count(), 80);
    }
}
