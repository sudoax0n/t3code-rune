//! Ports of other machines on this computer. A dev server that listens on another machine's
//! localhost opens here through a local port, for any app. Follows
//! `apps/web/src/state/portForwards.ts` and `apps/desktop/src/preview/LoopbackTunnel.ts`.
//!
//! A forward stays until [`stop`], quitting, or its machine is removed. While the machine is being
//! connected again, new connections wait for it.

mod forward;
mod owner;
mod tunnel;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rune::Tx;
use serde_json::Value;
use t3_backend::ConnectionKind;
use t3_core::intent::{Connected, Disconnected};
use t3_core::{App, EnvironmentId};
use t3_prefs::{server, t};
use t3_ui::{Toast, after, toast};
use url::{Host, Url};

use forward::Listener;
use tunnel::{Access, Refusal, Route};

/// [`forwards`] or [`sources`] differ.
pub struct Changed;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forward {
    pub environment: EnvironmentId,
    /// The port on the other machine.
    pub remote: u16,
    /// The port here.
    pub local: u16,
}

impl Forward {
    pub fn url(&self) -> String {
        format!("http://localhost:{}/", self.local)
    }
}

#[derive(Clone, Debug)]
pub enum Failure {
    /// The machine is this computer, where the port already answers.
    ThisComputer(u16),
    Unreachable,
    Other(String),
}

impl Failure {
    pub fn message(&self, app: &App) -> String {
        match self {
            Self::ThisComputer(port) => t!(
                app,
                "This environment runs on this computer, so localhost:{port} already reaches it.",
                port = port.to_string()
            ),
            Self::Unreachable => t!(
                app,
                "This environment can't be reached right now. Try again once it reconnects."
            ),
            Self::Other(why) => why.clone(),
        }
    }
}

/// Where a machine is, as told by its own answers. A saved address can lead back to this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Place {
    #[default]
    Unknown,
    Asking,
    Here,
    Elsewhere,
    /// It refuses this app its tunnel. Asked again after the next connection.
    Denied,
}

#[derive(Default)]
struct Machine {
    label: String,
    access: Arc<Access>,
    place: Place,
    /// Shared with listeners only once this connection proves it leads elsewhere.
    route: Option<Arc<Route>>,
    /// Failed tries to learn the place since.
    tries: u32,
}

#[derive(Default)]
struct Ports {
    machines: HashMap<EnvironmentId, Machine>,
    forwards: Vec<(Forward, Listener)>,
}

pub fn register(app: &mut App) {
    app.insert(Ports::default());
    app.on::<Connected>(|app, tx, Connected(id)| connected(app, tx, id));
    app.on::<Disconnected>(|app, tx, Disconnected(id)| {
        if let Some(machine) = app.get_mut::<Ports>().machines.get_mut(id) {
            machine.route = None;
            machine.place = Place::Unknown;
            machine.access.set(None);
            app.emit(tx, Changed);
        }
        forget_removed(app, tx);
    });
    // A machine can also be removed while it is not connected.
    app.on::<t3_backend::Changed>(|app, tx, _| forget_removed(app, tx));
    app.on::<t3_store::ShellChanged>(|app, tx, _| forget_removed(app, tx));
    app.on::<server::ServerConfigChanged>(|app, tx, it| settle(app, tx, &it.environment));
    app.on::<server::ServerSettingsChanged>(|app, tx, it| settle(app, tx, &it.environment));
    app.on::<t3_settings_connections::PermissionsChanged>(|app, tx, it| settle(app, tx, &it.0));
}

/// Every forward, in the order they were started.
pub fn forwards(app: &App) -> impl Iterator<Item = &Forward> {
    app.try_get::<Ports>().into_iter().flat_map(|ports| &ports.forwards).map(|(it, _)| it)
}

pub fn find<'a>(app: &'a App, environment: &str, remote: u16) -> Option<&'a Forward> {
    forwards(app).find(|it| *it.environment == *environment && it.remote == remote)
}

/// Whether ports of this environment can be forwarded here.
pub fn can_forward(app: &App, environment: &str) -> bool {
    machine(app, environment).is_some_and(|machine| machine.place == Place::Elsewhere)
        && is_allowed(app, environment)
}

/// A private SOCKS listener for a browser partition. The web view authenticates its own
/// connections and hands over only loopback destinations. Dropping it ends all of them.
pub struct BrowserProxy(Listener);

impl BrowserProxy {
    pub fn port(&self) -> u16 {
        self.0.local
    }
}

pub fn browser_proxy(
    app: &App,
    environment: &str,
    handshake: impl Fn(&std::net::TcpStream) -> std::io::Result<Option<u16>> + Send + Sync + 'static,
) -> Option<BrowserProxy> {
    if !can_forward(app, environment) {
        return None;
    }
    let access = machine(app, environment)?.access.clone();
    Listener::browser(access, Box::new(handshake)).ok().map(BrowserProxy)
}

/// The environments whose ports can be forwarded, with their names.
pub fn sources(app: &App) -> Vec<(EnvironmentId, String)> {
    let ids = app.environments.keys().filter(|id| can_forward(app, id));
    let mut all: Vec<_> = ids.map(|id| (id.clone(), label(app, id))).collect();
    all.sort_by_cached_key(|(id, label)| (label.to_lowercase(), id.clone()));
    all
}

/// The name of a machine with a forward, also while it is not connected.
pub fn label(app: &App, environment: &str) -> String {
    machine(app, environment).map_or(environment, |machine| &machine.label).to_owned()
}

/// Forwards a port and hands `done` what it became here. One that is already forwarded stays.
pub fn start(
    app: &mut App,
    tx: &mut Tx,
    environment: &EnvironmentId,
    remote: u16,
    done: impl FnOnce(&mut App, &mut Tx, Result<Forward, Failure>) + Send + 'static,
) {
    if remote == 0 || !is_allowed(app, environment) {
        return done(app, tx, Err(Failure::Unreachable));
    }
    if let Some(known) = find(app, environment, remote).cloned() {
        return done(app, tx, Ok(known));
    }
    let Some(machine) = machine(app, environment) else {
        return done(app, tx, Err(Failure::Unreachable));
    };
    let Some(route) = machine.route.clone() else {
        return done(app, tx, Err(Failure::Unreachable));
    };
    let access = Arc::downgrade(&machine.access);
    let environment = environment.clone();
    let probe = Arc::clone(&route);
    let open = move || match probe.leads_here() {
        Ok(true) => Err(Failure::ThisComputer(remote)),
        Err(_) => Err(Failure::Unreachable),
        Ok(false) => {
            let access = access.upgrade().ok_or(Failure::Unreachable)?;
            Listener::start(access, remote).map_err(|error| Failure::Other(error.to_string()))
        }
    };
    background(app, open, move |app, tx, opened| {
        let result = if current(app, &environment, &route) && is_allowed(app, &environment) {
            opened.map(|listener| keep(app, tx, environment, remote, listener))
        } else {
            Err(Failure::Unreachable)
        };
        done(app, tx, result);
    });
}

fn keep(
    app: &mut App,
    tx: &mut Tx,
    environment: EnvironmentId,
    remote: u16,
    listener: Listener,
) -> Forward {
    // Asked for twice at once.
    if let Some(known) = find(app, &environment, remote) {
        return known.clone();
    }
    let forward = Forward { environment, remote, local: listener.local };
    app.get_mut::<Ports>().forwards.push((forward.clone(), listener));
    changed(app, tx);
    forward
}

/// Gives the port back and ends the connections it carries.
pub fn stop(app: &mut App, tx: &mut Tx, environment: &str, remote: u16) {
    app.get_mut::<Ports>()
        .forwards
        .retain(|(it, _)| *it.environment != *environment || it.remote != remote);
    changed(app, tx);
}

pub fn stop_all(app: &mut App) {
    *app.get_mut::<Ports>() = Ports::default();
}

/// Opens a link from an environment in the person's own browser. One to another machine's
/// localhost is forwarded first, because that browser would find this computer's instead.
pub fn open_link(app: &mut App, tx: &mut Tx, environment: &EnvironmentId, url: &str) {
    let Some(port) = forwarded_port(app, environment, url) else {
        return t3_ui::open_link(app, tx, url);
    };
    let is_denied = machine(app, environment).is_none_or(|it| it.place == Place::Denied);
    if is_denied || !is_allowed(app, environment) {
        let why = t!(
            app,
            "localhost:{port} runs on another machine, and port forwarding isn't available for it right now.",
            port = port.to_string()
        );
        let title = t!(app, "Unable to open in browser");
        return toast(app, tx, Toast::error(title).description(why));
    }
    let url = url.to_owned();
    start(app, tx, environment, port, move |app, tx, started| match started {
        Ok(forward) => t3_ui::open_link(app, tx, &moved(&url, forward.local)),
        Err(Failure::ThisComputer(_)) => t3_ui::open_link(app, tx, &url),
        Err(failure) => {
            let title = t!(app, "Unable to open in browser");
            let why = failure.message(app);
            toast(app, tx, Toast::error(title).description(why));
        }
    });
}

/// Whether an address is on the localhost of another machine, out of this computer's reach.
pub fn needs_forward(app: &App, environment: &str, url: &str) -> bool {
    forwarded_port(app, environment, url).is_some()
}

fn forwarded_port(app: &App, environment: &str, url: &str) -> Option<u16> {
    let here = machine(app, environment).is_some_and(|it| it.place == Place::Here);
    web_port(url).filter(|_| !here && is_tunnelled(app, environment))
}

fn machine<'a>(app: &'a App, environment: &str) -> Option<&'a Machine> {
    app.try_get::<Ports>()?.machines.get(environment)
}

/// Whether the environment's localhost is not known to be this computer's: the servers this app
/// runs, also inside WSL, answer on it.
fn is_tunnelled(app: &App, environment: &str) -> bool {
    !t3_backend::connection(app, environment)
        .is_some_and(|it| matches!(it.kind, ConnectionKind::Local | ConnectionKind::Wsl))
}

/// Whether the machine is connected and lets others use its tunnel.
fn is_allowed(app: &App, environment: &str) -> bool {
    let Some(config) = server::config(app, environment) else { return false };
    let policy = config.get("managedPolicy");
    app.environments.contains_key(environment)
        && t3_settings_connections::permission(app, environment, "terminal:operate") == Some(true)
        && server::settings(app, environment).enable_preview_tunnel
        && policy.is_none_or(|policy| policy["limits"]["previewTunnel"] != Value::Bool(false))
}

fn current(app: &App, id: &str, route: &Arc<Route>) -> bool {
    machine(app, id).and_then(|it| it.route.as_ref()).is_some_and(|it| Arc::ptr_eq(it, route))
}

fn connected(app: &mut App, tx: &mut Tx, id: &EnvironmentId) {
    if !is_tunnelled(app, id) {
        return;
    }
    let (Some(signer), Some(environment)) = (t3_cloud::signer(app, id), app.environments.get(id))
    else {
        return;
    };
    let http_base = environment.http_base.trim_end_matches('/').to_owned();
    let label = environment.label.clone();
    let machine = app.get_mut::<Ports>().machines.entry(id.clone()).or_default();
    machine.label = label;
    machine.route = Some(Route::new(http_base, signer));
    (machine.place, machine.tries) = (Place::Unknown, 0);
    machine.access.set(None);
    settle(app, tx, id);
}

/// Learns where a machine is once it may be asked.
fn settle(app: &mut App, tx: &mut Tx, id: &EnvironmentId) {
    let allowed = is_allowed(app, id);
    let Some(machine) = app.get_mut::<Ports>().machines.get_mut(id) else { return };
    let Some(route) = machine.route.clone() else { return };
    if !allowed {
        machine.access.set(None);
        machine.place = Place::Unknown;
    } else if machine.place == Place::Unknown {
        machine.place = Place::Asking;
        let id = id.clone();
        let probe = Arc::clone(&route);
        background(
            app,
            move || probe.leads_here(),
            move |app, tx, answer| {
                learned(app, tx, id, route, answer);
            },
        );
    }
    app.emit(tx, Changed);
}

fn learned(
    app: &mut App,
    tx: &mut Tx,
    id: EnvironmentId,
    route: Arc<Route>,
    answer: Result<bool, Refusal>,
) {
    if !current(app, &id, &route) || !is_allowed(app, &id) {
        return;
    }
    let ports = app.get_mut::<Ports>();
    let Some(machine) = ports.machines.get_mut(&id) else { return };
    machine.place = match answer {
        Ok(true) => Place::Here,
        Ok(false) => {
            machine.access.set(Some(route));
            Place::Elsewhere
        }
        Err(Refusal::Denied) => Place::Denied,
        Err(Refusal::Port | Refusal::Unreachable) => {
            let wait = Duration::from_secs((1 << machine.tries.min(5)).min(30));
            machine.tries += 1;
            return after(app, wait, move |app, tx| {
                if current(app, &id, &route)
                    && let Some(machine) = app.get_mut::<Ports>().machines.get_mut(&id)
                {
                    machine.place = Place::Unknown;
                    settle(app, tx, &id);
                }
            });
        }
    };
    if matches!(machine.place, Place::Here | Place::Denied) {
        // A saved route may now lead back to this computer. Give its ports back.
        machine.access.set(None);
        ports.forwards.retain(|(forward, _)| forward.environment != id);
    }
    changed(app, tx);
}

/// Stops the forwards of machines that are no longer in the app's list.
fn forget_removed(app: &mut App, tx: &mut Tx) {
    let ports = app.get::<Ports>();
    let is_gone = |id: &&EnvironmentId| {
        !app.environments.contains_key(*id)
            && t3_backend::connection(app, id).is_none()
            && t3_cloud::phase(app, id).is_none()
    };
    let gone: Vec<_> = ports.machines.keys().filter(is_gone).cloned().collect();
    if gone.is_empty() {
        return;
    }
    let ports = app.get_mut::<Ports>();
    ports.machines.retain(|id, _| !gone.contains(id));
    ports.forwards.retain(|(forward, _)| !gone.contains(&forward.environment));
    changed(app, tx);
}

fn changed(app: &mut App, tx: &mut Tx) {
    app.emit(tx, Changed);
    tx.animated();
}

/// Runs `work` on its own thread and `done` with the result in the window that asked.
fn background<T: Send + 'static>(
    app: &App,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut App, &mut Tx, T) + Send + 'static,
) {
    let Some(handle) = app.handle.clone() else { return };
    let window = app.window().cloned();
    std::thread::spawn(move || {
        let result = work();
        handle.update(move |app: &mut App, tx: &mut Tx| {
            app.within(window.as_ref(), |app| done(app, tx, result));
        });
    });
}

/// The port of a web address on a machine's own localhost, or on all of its addresses.
fn web_port(url: &str) -> Option<u16> {
    let url = Url::parse(url).ok()?;
    let is_own = match url.host()? {
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback() || ip.is_unspecified(),
        Host::Ipv6(ip) => {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        }
    };
    if is_own && matches!(url.scheme(), "http" | "https") {
        url.port_or_known_default()
    } else {
        None
    }
}

/// `url` at the forward's end on this computer.
fn moved(url: &str, local: u16) -> String {
    let Ok(mut moved) = Url::parse(url) else { return url.to_owned() };
    let _ = moved.set_host(Some("localhost"));
    let _ = moved.set_port(Some(local));
    moved.into()
}

#[cfg(test)]
mod tests;
