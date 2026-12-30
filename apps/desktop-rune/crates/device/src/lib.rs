//! The iOS and Android device panel.

pub mod codec;
mod decode;
mod keys;
mod list;
mod live;
mod model;
mod net;
mod notices;
mod protocol;
mod rail;
mod record;
mod setup;
mod state;
mod stream;
mod tools;
mod workspace;

use rune::{Cx, El, Tx, col, el};
use t3_core::{App, ThreadRef};
use t3_prefs::t;
use t3_ui::{Button, Empty, Icon};

pub use model::{DeviceKey, Platform};

/// Enough to identify and label a tab before the server sends its first snapshot.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    pub key: DeviceKey,
    pub name: String,
    pub platform: Platform,
}

impl Target {
    pub fn find(app: &App, thread: &ThreadRef, key: &DeviceKey) -> Option<Self> {
        let device = state::session_device(app, thread, key)?;
        Some(Self { key: key.clone(), name: device.name.clone(), platform: device.platform })
    }

    pub fn description(&self, app: &App, thread: &ThreadRef) -> String {
        let state = state::environment(app, &thread.environment).map(|env| &env.state);
        let host = state
            .and_then(|state| state.host(&self.key.0))
            .map_or_else(|| t(app, "Device host", &[]), |host| host.label.clone());
        let version = state
            .and_then(|state| state.devices.iter().find(|device| device.is(&self.key)))
            .map(|device| device.version.as_str())
            .filter(|version| !version.is_empty())
            .unwrap_or(self.platform.name());
        format!("{host} · {version}")
    }
}

pub struct Picking(pub ThreadRef);
pub struct Picked(pub ThreadRef, pub Target);
pub struct Closed(pub ThreadRef, pub DeviceKey);

pub use state::{Ended, FloatRequested, Revealed, select, set_floating};

pub fn active_key(app: &App, thread: &ThreadRef) -> Option<DeviceKey> {
    app.try_get::<state::Devices>()?;
    Some(state::active(app, thread)?.key())
}

pub fn floating(
    app: &App,
    cx: &mut Cx<App>,
    thread: &ThreadRef,
    key: &DeviceKey,
) -> Option<(El, f32)> {
    app.environments.get(&thread.environment)?;
    let device = state::active(app, thread).filter(|device| device.is(key))?;
    let screen =
        live::live(app, thread).filter(|live| live.device.is(key)).and_then(|live| live.screen);
    let aspect =
        screen.map_or_else(|| workspace::usual_aspect(device.platform), |screen| screen.aspect());
    Some((workspace::view(app, cx, thread, device, None).w_full().h_full(), aspect))
}

pub fn register(app: &mut App) {
    state::register(app);
}

pub fn panel(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, target: Option<&DeviceKey>) -> El {
    let key = format!("devices-{}-{}", thread.environment, thread.thread);
    let (shown, hidden) = (thread.clone(), thread.clone());
    let root = col()
        .key(key.clone())
        .w_full()
        .h_full()
        .min_h(0.0)
        .on_mount(move |app: &mut App, tx: &mut Tx| state::shown(app, tx, &shown))
        .on_unmount(move |app: &mut App, tx: &mut Tx| state::hidden(app, tx, &hidden));
    let width = cx.layout_with(&key, |rect| rect[2]).unwrap_or(480.0);
    let Some(environment) = state::environment(app, &thread.environment) else { return root };
    if environment.needs_setup() {
        setup::dialog(app, &thread.environment, environment);
        let set_up = Button::new(t(app, "Set up devices", &[]))
            .key("device-set-up")
            .on_press(|app, tx| t3_ui::open(app, tx, state::SETUP));
        let title = t(app, "Devices", &[]);
        return root
            .child(Empty::new(title).icon(Icon::Smartphone).compact().action(set_up).build(app));
    }
    if !app.environments.contains_key(&thread.environment) {
        let message = t(app, "This environment is not connected.", &[]);
        return root.child(Empty::new(message).icon(Icon::Smartphone).compact().build(app));
    }
    let active = target.and_then(|key| state::session_device(app, thread, key));
    let loading = list::loading(app, thread, environment).filter(|_| active.is_none());
    let notices = notices::view(app, thread, environment, active.is_some());
    let is_loading = loading.is_some();
    let body = match (active, loading) {
        (Some(device), _) => workspace::view(app, cx, thread, device, Some(width)),
        (None, Some(loading)) => loading,
        (None, None) if target.is_some() => {
            let message = t(app, "This device is no longer available.", &[]);
            Empty::new(message).icon(Icon::Smartphone).compact().build(app)
        }
        (None, None) => list::view(app, thread, environment),
    };
    let body = el().w_full().grow(1.0).min_h(0.0).shrink().child(body.w_full().h_full());
    if is_loading {
        // Over the loading view, so a notice does not push it around.
        root.child(body).child(notices.absolute(0.0, 0.0))
    } else {
        root.child(notices).child(body)
    }
}
