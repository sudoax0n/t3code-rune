use std::time::{Duration, Instant};

use rune::Tx;
use serde_json::Value;
use t3_core::{App, EnvironmentId};
use t3_prefs::server;
use t3_settings_connections::{PermissionsChanged, permission};
use t3_ui::{Toast, dismiss_toast, is_toast_shown, toast};

use super::{Keybindings, file, open_file, state, t};

const WARNING: &str = "invalid-keybindings";

pub(super) struct Warning {
    environment: EnvironmentId,
    message: String,
    at: Instant,
    can_open: bool,
}

pub(super) fn register(app: &mut App) {
    app.on::<server::KeybindingsReloaded>(|app, tx, event| {
        if server::primary_environment(app).as_ref() == Some(&event.0) {
            update(app, tx, true);
        }
    });
    // The primary can change without either server sending another snapshot.
    app.on::<t3_prefs::keys::KeybindingsChanged>(|app, tx, _| update(app, tx, false));
    // Permissions and editor discovery can arrive after the initial config.
    app.on::<PermissionsChanged>(|app, tx, changed| refresh(app, tx, &changed.0));
    app.on::<server::ServerConfigChanged>(|app, tx, changed| {
        refresh(app, tx, &changed.environment)
    });
}

fn update(app: &mut App, tx: &mut Tx, reload: bool) {
    let primary = server::primary_environment(app);
    let current = primary.as_ref().and_then(|id| server::keybinding_config(app, id));
    let (Some(environment), Some(config)) = (primary, current) else {
        // Keep the last diagnostic for deduplication when the same machine reconnects.
        if is_toast_shown(app, WARNING) {
            dismiss_toast(app, tx, WARNING);
        }
        return;
    };
    let Some(issue) = config.get("issues").and_then(message) else {
        if state(app).warning.take().is_some() {
            dismiss_toast(app, tx, WARNING);
        }
        return;
    };
    let now = Instant::now();
    if app
        .get::<Keybindings>()
        .warning
        .as_ref()
        .is_some_and(|last| last.environment == environment && last.repeated(issue, reload, now))
    {
        return;
    }
    let warning = Warning {
        message: issue.to_owned(),
        at: now,
        can_open: can_open(app, &environment),
        environment,
    };
    state(app).warning = Some(warning);
    show(app, tx);
}

fn refresh(app: &mut App, tx: &mut Tx, environment: &EnvironmentId) {
    if !is_toast_shown(app, WARNING) {
        return;
    }
    let available = can_open(app, environment);
    if let Some(warning) = &mut state(app).warning
        && warning.environment == *environment
        && warning.can_open != available
    {
        warning.can_open = available;
        show(app, tx);
    }
}

fn message(issues: &Value) -> Option<&str> {
    issues.as_array()?.iter().find_map(|issue| {
        if issue["kind"].as_str()?.starts_with("keybindings.") {
            issue["message"].as_str()
        } else {
            None
        }
    })
}

impl Warning {
    fn repeated(&self, issue: &str, reload: bool, now: Instant) -> bool {
        // Reconnects repeat the snapshot. A save and its file watcher can both report a reload.
        self.message == issue && (!reload || now.duration_since(self.at) < Duration::from_secs(2))
    }
}

fn can_open(app: &App, environment: &EnvironmentId) -> bool {
    server::primary_environment(app).as_ref() == Some(environment)
        && permission(app, environment, "orchestration:operate") == Some(true)
        && file(app).is_some()
}

// A schema error can list every valid command before naming the bad field. Keep both
// ends of the diagnostic visible and leave room for the button.
fn summary(message: &str) -> String {
    let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = line.chars().count();
    if count <= 200 {
        return line;
    }
    let start: String = line.chars().take(100).collect();
    let end: String = line.chars().skip(count - 100).collect();
    format!("{}…{}", start.trim_end(), end.trim_start())
}

fn show(app: &mut App, tx: &mut Tx) {
    let Some(warning) = &app.get::<Keybindings>().warning else { return };
    let mut notice = Toast::warning(t(app, "Invalid keybindings configuration", &[]))
        .key(WARNING)
        .description(summary(&warning.message));
    if warning.can_open {
        let environment = warning.environment.clone();
        notice = notice.action(t(app, "Open keybindings.json", &[]), move |app, tx| {
            if can_open(app, &environment) {
                open_file(app, tx);
            }
        });
    }
    toast(app, tx, notice);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn losing_the_primary_machine_removes_its_open_file_action() {
        let mut app = App::default();
        let mut tx = Tx::default();
        t3_ui::register(&mut app);
        app.insert(Keybindings::default());
        register(&mut app);
        state(&mut app).warning = Some(Warning {
            environment: "away".into(),
            message: "bad rule".into(),
            can_open: true,
            at: Instant::now(),
        });
        show(&mut app, &mut tx);
        assert!(is_toast_shown(&app, WARNING));
        app.emit(&mut tx, t3_prefs::keys::KeybindingsChanged);
        assert!(!is_toast_shown(&app, WARNING));
    }

    #[test]
    fn only_the_first_shortcut_problem_is_reported() {
        let issues = json!([
            {"kind":"other", "message":"ignore"},
            {"kind":"keybindings.invalid-entry", "message":"bad rule"},
            {"kind":"keybindings.invalid-entry", "message":"another"}
        ]);
        assert_eq!(message(&issues), Some("bad rule"));
        assert_eq!(message(&json!([])), None);
    }

    #[test]
    fn a_long_list_of_commands_leaves_the_field_in_view() {
        let issue = format!("Expected {}\n at [\"command\"]", "α | ".repeat(500));
        let short = summary(&issue);
        assert!(short.starts_with("Expected "));
        assert!(short.ends_with("at [\"command\"]"));
        assert!(short.chars().count() <= 201);
    }

    #[test]
    fn reconnects_stay_quiet_but_a_later_save_can_warn_again() {
        let at = Instant::now();
        let last =
            Warning { environment: "home".into(), message: "bad rule".into(), can_open: true, at };
        let later = at + Duration::from_secs(3);
        assert!(last.repeated("bad rule", false, later));
        assert!(last.repeated("bad rule", true, at));
        assert!(!last.repeated("bad rule", true, later));
        assert!(!last.repeated("bad file", false, at));
    }
}
