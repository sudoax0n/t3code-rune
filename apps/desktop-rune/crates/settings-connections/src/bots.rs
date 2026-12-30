//! Bots need a complete server implementation and a session that can use it.

use rune::Tx;
use t3_core::{App, EnvironmentId, intent};
use t3_prefs::server;

use crate::permission;

/// Reading bot chats and running them use separate grants. Files and skills need file access.
fn setting(app: &App, environment: &str) -> Option<bool> {
    let enabled = server::confirmed_bool(app, environment, "botsEnabled")?;
    let granted = |scope| permission(app, environment, scope) == Some(true);
    let supported = app.environments.contains_key(environment)
        && server::capability(app, environment, "bots")
        && server::capability(app, environment, "botCare")
        && granted("orchestration:read")
        && granted("orchestration:operate")
        && granted("filesystem:read");
    supported.then_some(enabled)
}

/// A pending switch-on must not start streams before the server accepts it.
pub fn enabled(app: &App, environment: &str) -> bool {
    setting(app, environment) == Some(true) && server::settings(app, environment).bots_enabled
}

/// The Labs switch and the shortcut in New bot both change the environment's settings.
pub fn can_configure(app: &App, environment: &str) -> bool {
    let locked = server::config(app, environment)
        .and_then(|config| config.get("managedPolicy")?["lockedSettings"].as_array())
        .is_some_and(|keys| keys.iter().any(|key| key == "botsEnabled"));
    !locked
        && setting(app, environment).is_some()
        && permission(app, environment, "settings:write") == Some(true)
}

/// The config snapshot and session can arrive in either order.
pub fn on_change(app: &mut App, refresh: fn(&mut App, &mut Tx, &EnvironmentId)) {
    app.on::<intent::Connected>(move |app, tx, event| refresh(app, tx, &event.0));
    app.on::<intent::Disconnected>(move |app, tx, event| refresh(app, tx, &event.0));
    app.on::<crate::PermissionsChanged>(move |app, tx, event| refresh(app, tx, &event.0));
    app.on::<server::ServerSettingsChanged>(move |app, tx, event| {
        refresh(app, tx, &event.environment)
    });
}
