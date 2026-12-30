//! Device hosts and lists per environment, and which device each thread shows.

use std::collections::{HashMap, HashSet};

use rune::{TextEdit, Tx};
use serde_json::{Value, json};
use t3_core::{
    App, EnvironmentId, ThreadRef,
    intent::{Connected, Disconnected},
};
use t3_prefs::server;
use t3_rpc::{RpcError, StreamEvent, Subscription};
use t3_ui::Toast;

use crate::live::Live;
use crate::model::{self, Device, DeviceKey, HostStatus, ServiceState, Session};

/// A new session opened outside this client's picker.
pub struct Revealed {
    pub thread: ThreadRef,
    pub device: DeviceKey,
}

pub struct Ended {
    pub thread: ThreadRef,
    pub device: DeviceKey,
}

pub struct FloatRequested(pub ThreadRef);

/// The setup dialog's key.
pub const SETUP: &str = "device-setup";

#[derive(Default)]
pub struct Devices {
    environments: HashMap<EnvironmentId, Environment>,
    threads: HashMap<ThreadRef, Thread>,
    /// The device on screen in each thread that shows one.
    pub live: HashMap<ThreadRef, Live>,
    pub next_stream: u64,
}

/// What setup is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupWork {
    Hub,
    Check,
    Agent,
    Complete,
}

#[derive(Default)]
pub struct Environment {
    updates: Option<Subscription>,
    pub state: ServiceState,
    pub loaded: bool,
    pub error: Option<String>,
    /// Asking for the list also starts the hub, so it happens once each time a panel appears.
    listed: bool,
    seen: HashSet<Session>,
    baseline: bool,
    pub stopping: HashSet<DeviceKey>,
    pub stop_error: Option<String>,
    /// The discovery warning closed for each host. A different one shows again.
    pub dismissed: HashMap<String, String>,
    pub retrying: HashSet<String>,
    pub setup_step: usize,
    pub setup_work: Option<SetupWork>,
}

#[derive(Default)]
pub struct Thread {
    pub shown: bool,
    floating: bool,
    target: Option<DeviceKey>,
    pub opening: Option<Device>,
    pub error: Option<String>,
    /// Counts opens, so an answer to an old one changes nothing.
    operation: u64,
    pub fields: Fields,
}

/// What is typed in the tools drawer.
#[derive(Default)]
pub struct Fields {
    pub url: TextEdit,
    pub launch: TextEdit,
    pub latitude: TextEdit,
    pub longitude: TextEdit,
    pub app: TextEdit,
    pub permission: Option<&'static str>,
    pub push: TextEdit,
}

impl Environment {
    /// Devices wait until the person has looked at what they need and turned the hub on.
    pub fn needs_setup(&self) -> bool {
        self.loaded
            && (!self.state.onboarding_completed || self.state.host_status == HostStatus::Disabled)
    }
}

pub fn register(app: &mut App) {
    app.insert(Devices::default());
    app.on(|app, _, Connected(id): &Connected| {
        watch(app, id);
    });
    app.on::<server::ServerSettingsChanged>(|app, _, settings| {
        watch(app, &settings.environment);
    });
    app.on(|app, _, Disconnected(id): &Disconnected| {
        if let Some(environment) = app.get_mut::<Devices>().environments.get_mut(id) {
            environment.updates = None;
        }
    });
}

fn agent_access(app: &App, id: &EnvironmentId) -> bool {
    let settings = server::settings(app, id);
    settings.enable_device_support && settings.enable_agent_device_access
}

fn watch(app: &mut App, id: &EnvironmentId) {
    let needed = is_shown(app, id)
        || agent_access(app, id)
        || app
            .get::<Devices>()
            .threads
            .iter()
            .any(|(thread, state)| thread.environment == *id && state.floating);
    if needed {
        if environment(app, id).is_none_or(|env| env.updates.is_none()) {
            follow(app, id);
        }
    } else if let Some(env) = app.get_mut::<Devices>().environments.get_mut(id) {
        env.updates = None;
        env.baseline = false;
    }
}

pub fn set_floating(app: &mut App, thread: &ThreadRef, floating: bool) {
    thread_mut(app, thread).floating = floating;
    watch(app, &thread.environment);
}

pub fn environment<'a>(app: &'a App, id: &str) -> Option<&'a Environment> {
    app.get::<Devices>().environments.get(id)
}

pub fn environment_mut<'a>(app: &'a mut App, id: &EnvironmentId) -> &'a mut Environment {
    app.get_mut::<Devices>().environments.entry(id.clone()).or_default()
}

pub fn thread<'a>(app: &'a App, thread: &ThreadRef) -> Option<&'a Thread> {
    app.get::<Devices>().threads.get(thread)
}

pub fn thread_mut<'a>(app: &'a mut App, thread: &ThreadRef) -> &'a mut Thread {
    app.get_mut::<Devices>().threads.entry(thread.clone()).or_default()
}

/// The device `thread` shows: the one picked for it, while the server keeps it open.
pub fn active<'a>(app: &'a App, thread: &ThreadRef) -> Option<&'a Device> {
    let target = self::thread(app, thread)?.target.as_ref()?;
    session_device(app, thread, target)
}

pub fn session_device<'a>(
    app: &'a App,
    thread: &ThreadRef,
    target: &DeviceKey,
) -> Option<&'a Device> {
    let state = &environment(app, &thread.environment)?.state;
    let open = |session: &Session| {
        session.thread_id == *thread.thread
            && session.host_id == target.0
            && session.device_id == target.1
    };
    state.sessions.iter().any(open).then(|| state.devices.iter().find(|d| d.is(target)))?
}

/// Runs when a thread's device panel appears.
pub fn shown(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    thread_mut(app, thread).shown = true;
    let environment = environment_mut(app, &thread.environment);
    environment.listed = false;
    if environment.updates.is_none() {
        follow(app, &thread.environment);
    }
    list_once(app, &thread.environment);
    if environment_mut(app, &thread.environment).needs_setup() {
        t3_ui::open(app, tx, SETUP);
    }
}

pub fn hidden(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    thread_mut(app, thread).shown = false;
    environment_mut(app, &thread.environment).setup_step = 0;
    t3_ui::close(app, tx, SETUP);
    watch(app, &thread.environment);
}

fn is_shown(app: &App, id: &EnvironmentId) -> bool {
    let threads = &app.get::<Devices>().threads;
    threads.iter().any(|(thread, state)| state.shown && thread.environment == *id)
}

/// Subscribes to the environment's device state, again if it already was.
pub fn follow(app: &mut App, id: &EnvironmentId) {
    let theirs = id.clone();
    let updates =
        app.subscribe(id, "subscribeDeviceState", json!({}), move |app, tx, event| match event {
            StreamEvent::Values(values) => {
                for value in values {
                    update(app, tx, &theirs, value);
                }
            }
            StreamEvent::End(Err(error)) => {
                environment_mut(app, &theirs).error = Some(model::error_text(&error));
            }
            StreamEvent::End(Ok(_)) => {}
        });
    let environment = environment_mut(app, id);
    environment.updates = updates;
    environment.error = None;
}

fn update(app: &mut App, tx: &mut Tx, id: &EnvironmentId, value: Value) {
    let environment = environment_mut(app, id);
    let set_up = !environment.needs_setup();
    match ServiceState::read(value) {
        Ok(state) => {
            environment.state = state;
            environment.loaded = true;
            environment.error = None;
        }
        Err(error) => {
            environment.error = Some(error.to_string());
            return;
        }
    }
    sessions_changed(app, tx, id, agent_access(app, id));
    tx.animated();
    if is_shown(app, id) {
        list_once(app, id);
    }
    let needs_setup = environment_mut(app, id).needs_setup();
    if is_shown(app, id) && needs_setup == set_up {
        if needs_setup { t3_ui::open(app, tx, SETUP) } else { t3_ui::close(app, tx, SETUP) }
    }
}

fn sessions_changed(app: &mut App, tx: &mut Tx, id: &EnvironmentId, reveal: bool) {
    let environment = environment_mut(app, id);
    // An opening session can arrive before its device summary. Wait for both.
    let sessions: HashSet<_> = environment
        .state
        .sessions
        .iter()
        .filter(|session| {
            environment.seen.contains(*session)
                || environment.state.devices.iter().any(|device| {
                    device.id == session.device_id && device.host_id == session.host_id
                })
        })
        .cloned()
        .collect();
    let mut new: Vec<_> = sessions.difference(&environment.seen).cloned().collect();
    new.sort_by(|a, b| a.opened_at.cmp(&b.opened_at));
    let previous = std::mem::replace(&mut environment.seen, sessions);
    let baseline = std::mem::replace(&mut environment.baseline, true);
    let thread_ref = |session: &Session| ThreadRef {
        environment: id.clone(),
        thread: session.thread_id.as_str().into(),
    };
    let ended: Vec<_> = previous
        .into_iter()
        .filter(|old| {
            !environment.state.sessions.iter().any(|now| {
                now.thread_id == old.thread_id
                    && now.host_id == old.host_id
                    && now.device_id == old.device_id
            })
        })
        .collect();
    for session in ended {
        app.emit(
            tx,
            Ended { thread: thread_ref(&session), device: (session.host_id, session.device_id) },
        );
    }
    for session in new {
        let of = thread_ref(&session);
        let key = (session.host_id, session.device_id);
        let picker = thread(app, &of).is_some_and(|state| {
            state.opening.as_ref().is_some_and(|device| {
                device.host_id == key.0
                    && device.id == session.opened_as.as_ref().unwrap_or(&key.1).as_str()
            })
        });
        if picker {
            continue;
        }
        if baseline && reveal {
            app.emit(tx, Revealed { thread: of, device: key });
        } else if active(app, &of).is_none()
            && thread(app, &of).is_none_or(|state| state.opening.is_none())
        {
            select(app, &of, key);
        }
    }
}

fn list_once(app: &mut App, id: &EnvironmentId) {
    let environment = environment_mut(app, id);
    let off = environment.state.host_status == HostStatus::Disabled;
    if off {
        environment.listed = false;
    } else if environment.loaded && !std::mem::replace(&mut environment.listed, true) {
        app.call(id, "device.list", json!({}), |_, _, _| {});
    }
}

pub fn refresh(app: &mut App, id: &EnvironmentId) {
    app.call(id, "device.list", json!({}), |_, _, _| {});
}

/// Asks one host for its devices again, or to start again after it failed.
pub fn retry_host(app: &mut App, id: &EnvironmentId, host: &str, failed: bool) {
    environment_mut(app, id).retrying.insert(host.to_owned());
    let (theirs, host) = (id.clone(), host.to_owned());
    let payload = if failed { json!({ "retryHostId": host }) } else { json!({}) };
    app.call(id, "device.list", payload, move |app, tx, result| {
        environment_mut(app, &theirs).retrying.remove(&host);
        if let (true, Err(error)) = (failed, result) {
            report(app, tx, &error);
        }
    });
}

fn report(app: &mut App, tx: &mut Tx, error: &RpcError) {
    t3_ui::toast(app, tx, Toast::error(model::error_text(error)));
}

pub fn open(app: &mut App, thread: &ThreadRef, device: Device) {
    let payload = json!({
        "threadId": &*thread.thread,
        "hostId": device.host_id,
        "deviceId": device.id,
        "platform": device.platform.wire(),
    });
    let state = thread_mut(app, thread);
    state.operation += 1;
    let operation = state.operation;
    state.opening = Some(device);
    state.error = None;
    let of = thread.clone();
    app.call(&thread.environment, "device.open", payload, move |app, tx, result| {
        let on_screen = crate::live::live(app, &of).is_some();
        let state = thread_mut(app, &of);
        if state.operation != operation {
            return;
        }
        let Some(requested) = state.opening.take() else { return };
        match result {
            Ok(session) => {
                let id = |name: &str| session[name].as_str().unwrap_or_default().to_owned();
                let key = (id("hostId"), id("deviceId"));
                let target = crate::Target {
                    key: key.clone(),
                    name: requested.name,
                    platform: requested.platform,
                };
                // Another tab may have come to the front while this device booted.
                if !on_screen {
                    state.target = Some(key);
                }
                // Some servers acknowledge an open before publishing the snapshot.
                if let Ok(opened) = serde_json::from_value::<Session>(session) {
                    environment_mut(app, &of.environment).seen.insert(opened);
                }
                app.emit(tx, crate::Picked(of, target));
            }
            Err(error) => state.error = Some(model::error_text(&error)),
        }
        tx.animated();
    });
}

pub fn select(app: &mut App, thread: &ThreadRef, key: DeviceKey) {
    thread_mut(app, thread).target = Some(key);
}

/// Closing a tab leaves its device running and open for the thread.
pub fn close(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    if let Some(key) = thread_mut(app, thread).target.take() {
        app.emit(tx, crate::Closed(thread.clone(), key));
    }
}

pub fn power_off(app: &mut App, thread: &ThreadRef) {
    let state = thread_mut(app, thread);
    let Some((host, device)) = state.target.clone() else { return };
    // Powering off this tab must not cancel another tab's pending open.
    let operation = state.operation;
    state.error = None;
    let payload = json!({
        "threadId": &*thread.thread, "hostId": host, "deviceId": device, "shutdown": true,
    });
    let of = thread.clone();
    app.call(&thread.environment, "device.close", payload, move |app, tx, result| {
        let state = thread_mut(app, &of);
        if state.operation == operation {
            match result {
                Ok(_) => {
                    let key = (host, device);
                    if state.target.as_ref() == Some(&key) {
                        state.target = None;
                    }
                    app.emit(tx, crate::Closed(of, key));
                }
                Err(error) => state.error = Some(model::error_text(&error)),
            }
            tx.animated();
        }
    });
}

/// Shuts devices down for every thread.
pub fn stop(app: &mut App, id: &EnvironmentId, devices: Vec<Device>) {
    environment_mut(app, id).stop_error = None;
    for device in devices {
        let key = device.key();
        if !environment_mut(app, id).stopping.insert(key.clone()) {
            continue;
        }
        let payload = json!({
            "hostId": device.host_id, "deviceId": device.id, "platform": device.platform.wire(),
        });
        let theirs = id.clone();
        app.call(id, "device.shutdown", payload, move |app, tx, result| {
            let environment = environment_mut(app, &theirs);
            environment.stopping.remove(&key);
            if let Err(error) = result {
                environment.stop_error.get_or_insert(model::error_text(&error));
            }
            tx.animated();
        });
    }
}

pub fn configure(app: &mut App, id: &EnvironmentId, work: SetupWork, payload: Value) {
    environment_mut(app, id).setup_work = Some(work);
    let theirs = id.clone();
    app.call(id, "device.configure", payload, move |app, tx, result| {
        environment_mut(app, &theirs).setup_work = None;
        if let Err(error) = result {
            report(app, tx, &error);
        }
    });
}

pub fn check_support(app: &mut App, id: &EnvironmentId) {
    environment_mut(app, id).setup_work = Some(SetupWork::Check);
    let theirs = id.clone();
    app.call(id, "device.list", json!({}), move |app, _, _| {
        environment_mut(app, &theirs).setup_work = None;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_session_cannot_borrow_the_same_device_id_from_another_host_or_thread() {
        let mut app = App::default();
        register(&mut app);
        let thread = ThreadRef { environment: "studio".into(), thread: "one".into() };
        let local = ("local".into(), "phone".into());
        let remote = ("remote".into(), "phone".into());
        environment_mut(&mut app, &thread.environment).state = ServiceState::read(json!({
            "sessions":[
                {"threadId":"one","hostId":"remote","deviceId":"phone","openedAt":"1"},
                {"threadId":"two","hostId":"local","deviceId":"phone","openedAt":"2"}
            ],
            "devices":[
                {"hostId":"local","id":"phone","name":"Local","platform":"ios"},
                {"hostId":"remote","id":"phone","name":"Remote","platform":"ios"}
            ]
        }))
        .unwrap();
        assert!(session_device(&app, &thread, &local).is_none());
        assert_eq!(session_device(&app, &thread, &remote).unwrap().name, "Remote");
        environment_mut(&mut app, &thread.environment).state.devices.pop();
        assert!(session_device(&app, &thread, &remote).is_none());
    }

    #[test]
    fn only_new_sessions_with_a_device_and_no_picker_reveal() {
        let mut app = App::default();
        register(&mut app);
        app.insert(Vec::<(ThreadRef, DeviceKey)>::new());
        app.on::<Revealed>(|app, _, shown| {
            app.get_mut::<Vec<(ThreadRef, DeviceKey)>>()
                .push((shown.thread.clone(), shown.device.clone()))
        });
        let id: EnvironmentId = "studio".into();
        let thread = ThreadRef { environment: id.clone(), thread: "one".into() };
        let mut snapshot = json!({
            "sessions":[{"threadId":"one","hostId":"local","deviceId":"live","openedAt":"1"}],
            "devices":[{"hostId":"local","id":"live","name":"Phone","platform":"android"}]
        });
        let apply = |app: &mut App, value: &Value| {
            environment_mut(app, &id).state = ServiceState::read(value.clone()).unwrap();
            sessions_changed(app, &mut Tx::default(), &id, true);
        };
        apply(&mut app, &snapshot);
        snapshot["sessions"][0]["openedAt"] = json!("2");
        snapshot["sessions"][0]["openedAs"] = json!("avd");
        let mut requested = active(&app, &thread).unwrap().clone();
        requested.id = "avd".into();
        thread_mut(&mut app, &thread).opening = Some(requested);
        apply(&mut app, &snapshot);
        thread_mut(&mut app, &thread).opening = None;
        snapshot["sessions"][0]["threadId"] = json!("two");
        snapshot["sessions"][0]["hostId"] = json!("other");
        apply(&mut app, &snapshot);
        assert!(app.get::<Vec<(ThreadRef, DeviceKey)>>().is_empty());
        snapshot["devices"][0]["hostId"] = json!("other");
        apply(&mut app, &snapshot);
        apply(&mut app, &snapshot);
        let expected = ThreadRef { environment: id, thread: "two".into() };
        assert_eq!(
            app.get::<Vec<(ThreadRef, DeviceKey)>>(),
            &[(expected, ("other".into(), "live".into()))]
        );
    }
}
