//! The environments and servers behind the public functions.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rune::Tx;
use t3_core::{App, EnvironmentId, intent};

use crate::catalog::{Address, Catalog, Route, Saved, Secrets};
use crate::connection::{
    Blocked, Connection, ConnectionStatus, Connector, Failure, Link, Phase, Update,
};
use crate::connectors::{Credential, OwnServer, Paired, attached_server};
use crate::copy_threads::Copier;
use crate::http::Descriptor;
use crate::message::Message;
use crate::own_server::{add_own_server, save_settings, start_server, stop_server};
use crate::pairing::PairingTarget;
use crate::paths::Home;
use crate::removal::removed;
use crate::routes::{RouteInfo, Routes, Shared};
use crate::server::launch::persistent_id;
use crate::server::{Server, ServerPhase, ServerStatus};
use crate::settings::DesktopSettings;
use crate::ssh::{Ask, PasswordQuestion, Passwords, Ssh, SshTarget};
use crate::wsl;
use crate::{LOCAL, QUIT_LIMIT, WSL};

/// Emitted when a connection or server is added, removed or changes its status.
pub struct Changed;

#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionKind {
    /// Run by this app on this computer.
    Local,
    /// Run by this app inside WSL.
    Wsl,
    /// A paired server at `address`.
    Remote,
    Ssh(SshTarget),
    /// Added with `add_connector`.
    Custom,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionInfo {
    pub id: Arc<str>,
    /// Known once it has connected; saved environments always know it.
    pub environment: Option<EnvironmentId>,
    pub kind: ConnectionKind,
    pub label: String,
    /// What to show for where it is: a URL, or `user@host`.
    pub address: Option<String>,
    /// The ways to reach a saved environment, the preferred one first. `kind` and `address` are
    /// those of the one in use. Empty for environments that are not in the saved list.
    pub routes: Vec<RouteInfo>,
    pub enabled: bool,
    pub status: ConnectionStatus,
}

pub struct Entry {
    pub info: ConnectionInfo,
    /// Tells late news from a connection that was replaced under the same id.
    pub serial: u64,
    pub connection: Option<Connection>,
    pub server: Option<Running>,
    /// Set for saved environments.
    pub routes: Option<Shared>,
    /// Where the connector finds the server this app runs.
    pub address: Arc<Mutex<Option<String>>>,
    /// The connection's own view, before the server's state is taken into account.
    pub status: ConnectionStatus,
}

impl Entry {
    pub fn worker(&self) -> Option<&Connection> {
        self.connection.as_ref()
    }

    /// Shows the routes as they are now.
    fn show_routes(&mut self) {
        let Some(routes) = &self.routes else { return };
        self.info.routes = routes.infos();
        if let Some(main) = routes.main() {
            self.info.kind = match main.ssh() {
                Some(target) => ConnectionKind::Ssh(target.clone()),
                None => ConnectionKind::Remote,
            };
            self.info.address = Some(main.shown());
        }
    }

    /// Whether the open connection goes over another route than this one.
    fn is_open_elsewhere(&self, route: &str) -> bool {
        self.status.phase == Phase::Connected
            && self.info.routes.iter().any(|known| known.in_use && &*known.id != route)
    }

    /// A server that is still starting is not a connection that is turned off.
    pub fn settle(&mut self) {
        self.info.status = self.status.clone();
        let Some(server) = &self.server else { return };
        if self.status.phase != Phase::Available || !self.info.enabled {
            return;
        }
        let status = &server.status;
        self.info.status = match status.phase {
            ServerPhase::Off => return,
            ServerPhase::Stopped => ConnectionStatus {
                phase: Phase::Blocked,
                failure: status.failure.as_ref().map(|failure| {
                    Failure::blocked(Blocked::Configuration, failure.reason.clone())
                }),
                ..Default::default()
            },
            _ => ConnectionStatus {
                phase: Phase::Connecting,
                attempt: status.restarts + 1,
                failure: status
                    .failure
                    .as_ref()
                    .map(|failure| Failure::transient(failure.reason.clone())),
                retry_at_ms: None,
            },
        };
    }
}

pub struct Running {
    pub process: Server,
    pub status: ServerStatus,
}

type Job = Box<dyn FnOnce() + Send>;

pub struct Backend {
    pub attached: bool,
    pub home: Result<Home, String>,
    pub settings: DesktopSettings,
    /// What the running server was started with.
    pub server_settings: Arc<Mutex<DesktopSettings>>,
    /// Signs the bootstrap credentials of this run.
    pub secret: String,
    pub catalog: Catalog,
    pub secrets: Result<Secrets, String>,
    pub passwords: Passwords,
    pub entries: Vec<Entry>,
    pub questions: VecDeque<PasswordQuestion>,
    pub answer: rune::TextEdit,
    pub serial: u64,
    pub copier: Copier,
    /// Runs file and keyring writes one after another, off the UI thread.
    writer: Sender<Job>,
}

impl Backend {
    pub fn new(home: Result<Home, String>) -> Self {
        let settings = home.as_ref().map(DesktopSettings::load).unwrap_or_default();
        let (writer, jobs) = channel::<Job>();
        std::thread::spawn(move || jobs.into_iter().for_each(|job| job()));
        Self {
            attached: false,
            server_settings: Arc::new(Mutex::new(settings.clone())),
            settings,
            secret: crate::random::hex::<32>(),
            catalog: home.as_ref().map(Catalog::load).unwrap_or_default(),
            secrets: home.as_ref().map(Secrets::new).map_err(Clone::clone),
            passwords: Passwords::default(),
            entries: Vec::new(),
            questions: VecDeque::new(),
            answer: rune::TextEdit::default(),
            serial: 0,
            copier: Copier::new(home.as_ref().ok()),
            writer,
            home,
        }
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| &*entry.info.id == id).or_else(|| {
            self.entries.iter().find(|entry| entry.info.environment.as_deref() == Some(id))
        })
    }

    pub fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        let id = Arc::clone(&self.entry(id)?.info.id);
        self.entries.iter_mut().find(|entry| entry.info.id == id)
    }

    pub fn write(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.writer.send(Box::new(job));
    }

    fn save_catalog(&self) {
        let catalog = self.catalog.clone();
        self.write(move || {
            if let Err(error) = catalog.save() {
                eprintln!("could not save the environment list: {error}");
            }
        });
    }
}

/// Failure for a debug build that was pointed at the live home.
pub fn no_home(error: &str) -> Failure {
    Failure::blocked(Blocked::Configuration, Message::plain(error.to_owned()))
}

/// Runs `work` on its own thread and `done` with the result on the UI thread.
pub fn background<T: Send + 'static>(
    app: &App,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut App, &mut Tx, T) + Send + 'static,
) {
    let Some(handle) = app.handle.clone() else { return };
    std::thread::spawn(move || {
        let result = work();
        handle.update(move |app: &mut App, tx: &mut Tx| done(app, tx, result));
    });
}

pub fn start(app: &mut App) {
    if let Some((url, token)) = attached_server() {
        app.get_mut::<Backend>().attached = true;
        let connector = OwnServer {
            address: Arc::new(Mutex::new(Some(url.clone()))),
            credential: Credential::Once(token),
            token: None,
        };
        let info = info(LOCAL, ConnectionKind::Local, "Local environment", Some(url), true);
        add_entry(app, info, Some(Box::new(connector)));
        return;
    }
    let settings = app.get::<Backend>().settings.clone();
    let wsl_only = cfg!(windows) && settings.wsl_only;
    if !wsl_only {
        let label = if cfg!(windows) { "Windows" } else { "Local environment" };
        add_own_server(
            app,
            LOCAL,
            ConnectionKind::Local,
            label,
            settings.local_environment_enabled,
        );
    }
    if cfg!(windows) && (wsl_only || settings.wsl_backend_enabled) {
        let label = wsl::label(settings.wsl_distro.as_deref(), !wsl_only);
        add_own_server(app, WSL, ConnectionKind::Wsl, &label, true);
    }
    for saved in app.get::<Backend>().catalog.environments.clone() {
        add_saved(app, saved);
    }
}

pub fn info(
    id: &str,
    kind: ConnectionKind,
    label: &str,
    address: Option<String>,
    enabled: bool,
) -> ConnectionInfo {
    ConnectionInfo {
        id: id.into(),
        environment: None,
        kind,
        label: label.to_owned(),
        address,
        routes: Vec::new(),
        enabled,
        status: ConnectionStatus::default(),
    }
}

/// Puts an entry in the list, in place of one with the same id, and starts connecting.
pub fn add_entry(app: &mut App, info: ConnectionInfo, connector: Option<Box<dyn Connector>>) {
    let handle = app.handle.clone();
    let backend = app.get_mut::<Backend>();
    backend.serial += 1;
    let serial = backend.serial;
    let id = Arc::clone(&info.id);
    let connection = connector.zip(handle).map(|(connector, handle)| {
        Connection::start(connector, info.enabled, move |update| {
            let id = Arc::clone(&id);
            handle
                .update(move |app: &mut App, tx: &mut Tx| on_update(app, tx, &id, serial, update));
        })
    });
    let entry = Entry {
        info,
        serial,
        connection,
        server: None,
        routes: None,
        address: Arc::default(),
        status: ConnectionStatus::default(),
    };
    match backend.entries.iter_mut().find(|old| old.info.id == entry.info.id) {
        Some(old) => *old = entry,
        None => backend.entries.push(entry),
    }
}

fn on_update(app: &mut App, tx: &mut Tx, id: &str, serial: u64, update: Update) {
    let backend = app.get_mut::<Backend>();
    let Some(entry) = backend.entry_mut(id).filter(|entry| entry.serial == serial) else { return };
    entry.show_routes();
    match update {
        Update::Status(status) => {
            entry.status = status;
            entry.settle();
        }
        Update::Connected(Link { id: environment, environment: details, build }) => {
            entry.info.environment = Some(environment.clone());
            let own = matches!(entry.info.kind, ConnectionKind::Local | ConnectionKind::Wsl);
            let renamed = !own && entry.info.label != details.label;
            if renamed {
                entry.info.label.clone_from(&details.label);
            }
            let known = backend.catalog.environments.iter_mut();
            if let Some(saved) =
                known.into_iter().find(|saved| renamed && *saved.environment_id == *environment)
            {
                saved.label.clone_from(&details.label);
                backend.save_catalog();
            }
            app.environments.insert(environment.clone(), details);
            app.server_builds.insert(environment.clone(), build);
            app.emit(tx, intent::Connected(environment));
        }
        Update::Disconnected(environment) => {
            disconnected(app, tx, id, &environment);
        }
    }
    app.emit(tx, Changed);
}

/// Takes an environment out of the app, unless another connection to the same one is open.
pub fn disconnected(app: &mut App, tx: &mut Tx, id: &str, environment: &EnvironmentId) {
    let elsewhere = app.get::<Backend>().entries.iter().any(|entry| {
        &*entry.info.id != id
            && entry.info.environment.as_ref() == Some(environment)
            && entry.status.phase == Phase::Connected
    });
    if !elsewhere && app.environments.remove(environment).is_some() {
        app.emit(tx, intent::Disconnected(environment.clone()));
    }
}

fn add_saved(app: &mut App, saved: Saved) {
    let environment = EnvironmentId::from(saved.environment_id.as_str());
    let Ok(secrets) = app.get::<Backend>().secrets.clone() else { return };
    let ssh = SshParts::of(app, secrets.clone());
    let id = saved.environment_id;
    let make = move |route: &Route| -> Box<dyn Connector> {
        let (environment, token) = (id.clone(), route.token(&id).to_owned());
        match &route.address {
            Address::Bearer { http_base } => {
                let (http_base, secrets) = (http_base.clone(), secrets.clone());
                Box::new(Paired { http_base, environment, token, secrets })
            }
            Address::Ssh { target } => {
                Box::new(ssh.connector(target.clone(), Some(environment), token))
            }
        }
    };
    let routes = Shared::new(saved.routes);
    let connector = Routes::new(environment.to_string(), routes.clone(), Box::new(make));
    // The routes fill in what kind it is and where.
    let mut info = info(&environment, ConnectionKind::Remote, &saved.label, None, saved.enabled);
    info.environment = Some(Arc::clone(&environment));
    add_entry(app, info, Some(Box::new(connector)));
    let entry = app.get_mut::<Backend>().entry_mut(&environment).expect("it was just added");
    entry.routes = Some(routes);
    entry.show_routes();
}

/// What every SSH connection of this app shares.
struct SshParts {
    secrets: Secrets,
    passwords: Passwords,
    ask: Ask,
    launcher: Option<PathBuf>,
}

impl SshParts {
    fn of(app: &App, secrets: Secrets) -> Self {
        let backend = app.get::<Backend>();
        let handle = app.handle.clone();
        let ask: Ask = Arc::new(move |question| {
            if let Some(handle) = &handle {
                handle.update(|app: &mut App, tx: &mut Tx| crate::view::ask(app, tx, question));
            }
        });
        let launcher = backend.home.as_ref().ok().map(|home| home.state.join("ssh-launcher-id"));
        Self { secrets, passwords: backend.passwords.clone(), ask, launcher }
    }

    /// Reads the launcher's id from disk.
    fn connector(&self, target: SshTarget, environment: Option<String>, token: String) -> Ssh {
        // Two connections that start at once must not each make up an id.
        static READING: Mutex<()> = Mutex::new(());
        let reading = READING.lock().unwrap_or_else(PoisonError::into_inner);
        let launcher = self.launcher.as_deref().and_then(persistent_id);
        drop(reading);
        Ssh {
            target,
            environment,
            token,
            secrets: self.secrets.clone(),
            passwords: self.passwords.clone(),
            ask: self.ask.clone(),
            launcher,
            tunnel: None,
        }
    }
}

/// Keeps a machine that was just paired with, and connects to it. One that is saved already gets
/// one more route, or a new token for the route it has.
pub fn save(app: &mut App, tx: &mut Tx, paired: Saved) -> Result<EnvironmentId, Failure> {
    let id = EnvironmentId::from(paired.environment_id.as_str());
    let own = app.get::<Backend>().entry(&id).filter(|entry| entry.info.id != id);
    if own.is_some() {
        // This computer's own server needs no second route.
        return Ok(id);
    }
    let Some(route) = paired.routes.first().map(|route| route.address.id()) else { return Ok(id) };
    let backend = app.get_mut::<Backend>();
    backend.catalog.put(paired);
    if let Some(entry) = backend.entry_mut(&id).filter(|entry| entry.routes.is_some()) {
        entry.info.enabled = true;
        entry.routes.iter().for_each(|routes| routes.trust(&route));
        change_routes(app, tx, &id, |entry| !entry.is_open_elsewhere(&route));
        let entry = app.get::<Backend>().entry(&id);
        if let Some(connection) = entry.and_then(Entry::worker) {
            connection.enable(true);
        }
        return Ok(id);
    }
    backend.save_catalog();
    let saved = backend.catalog.get(&id).expect("it was just put there").clone();
    let was_open = backend.entry(&id).is_some();
    add_saved(app, saved);
    if was_open {
        disconnected(app, tx, "", &id);
    }
    app.emit(tx, Changed);
    Ok(id)
}

/// Saves the list of routes after a change and hands it to the connection. An open session goes on
/// unless `cut` says that it depends on what changed. Then it connects again.
fn change_routes(app: &mut App, tx: &mut Tx, id: &str, cut: impl FnOnce(&Entry) -> bool) {
    let backend = app.get_mut::<Backend>();
    backend.save_catalog();
    let routes = backend.catalog.get(id).map(|saved| saved.routes.clone());
    // Older versions look for the token under the environment's id. When the route that has it
    // there is gone, that is a copy of the first one's.
    if let Some([first, others @ ..]) = routes.as_deref()
        && let Some(own) = first.credential.clone()
        && others.iter().all(|route| route.credential.is_some())
        && let Ok(secrets) = backend.secrets.clone()
    {
        let id = id.to_owned();
        backend.write(move || {
            let copied = secrets
                .read(&own)
                .and_then(|token| token.map_or(Ok(()), |token| secrets.write(&id, &token)));
            if let Err(error) = copied {
                eprintln!("could not copy a saved token: {error}");
            }
        });
    }
    if let Some(entry) = backend.entry_mut(id)
        && let Some((shared, routes)) = entry.routes.as_ref().zip(routes)
    {
        shared.set(routes);
        if cut(entry)
            && let Some(connection) = entry.worker()
        {
            connection.reconnect();
        }
        entry.show_routes();
    }
    app.emit(tx, Changed);
}

/// Pairs with a code. With `expected` the address must lead to that machine.
pub fn pair(
    app: &App,
    target: PairingTarget,
    expected: Option<String>,
    done: impl FnOnce(&mut App, &mut Tx, Result<EnvironmentId, Failure>) + Send + 'static,
) {
    let backend = app.get::<Backend>();
    let (secrets, known) = (backend.secrets.clone(), backend.catalog.clone());
    let redeem = move || {
        let secrets = secrets.as_ref().map_err(|error| no_home(error))?;
        target.redeem(secrets, &known, expected.as_deref())
    };
    background(app, redeem, |app, tx, saved| {
        let result = saved.and_then(|saved| save(app, tx, saved));
        done(app, tx, result);
    });
}

pub fn add_ssh(
    app: &App,
    target: SshTarget,
    expected: Option<String>,
    done: impl FnOnce(&mut App, &mut Tx, Result<EnvironmentId, Failure>) + Send + 'static,
) {
    let backend = app.get::<Backend>();
    let known = backend.catalog.clone();
    let parts = backend.secrets.clone().map(|secrets| SshParts::of(app, secrets));
    let add = move || {
        let parts = parts.map_err(|error| no_home(&error))?;
        let mut ssh = parts.connector(target.resolve(), None, String::new());
        ssh.add(&known, expected.as_deref())
    };
    background(app, add, |app, tx, saved: Result<Saved, Failure>| {
        let result = saved.and_then(|saved| save(app, tx, saved));
        done(app, tx, result);
    });
}

pub fn update_address(
    app: &App,
    id: &str,
    address: &str,
    done: impl FnOnce(&mut App, &mut Tx, Result<(), Failure>) + Send + 'static,
) {
    let blocked = |message: Message| Failure::blocked(Blocked::Configuration, message);
    let http_base = match app.get::<Backend>().catalog.get(id).map(|saved| &*saved.routes) {
        None => Err(blocked("This environment is no longer saved.".into())),
        Some([Route { address: Address::Bearer { .. }, .. }]) => {
            crate::pairing::http_base(address).map_err(blocked)
        }
        Some(_) => Err(blocked("Only saved bearer environments can be edited.".into())),
    };
    let id = id.to_owned();
    let check = move || {
        let http_base = http_base?;
        Descriptor::fetch(&http_base)?.must_be(&id)?;
        Ok((id, http_base))
    };
    background(app, check, |app, tx, checked: Result<_, Failure>| {
        let result = checked.map(|(id, http_base)| move_route(app, tx, &id, http_base));
        done(app, tx, result);
    });
}

/// Gives the only route of a machine a new address. Its token stays.
fn move_route(app: &mut App, tx: &mut Tx, id: &str, http_base: String) {
    let backend = app.get_mut::<Backend>();
    let Some(saved) = backend.catalog.get_mut(id) else { return };
    let [route] = &mut *saved.routes else { return };
    route.address = Address::Bearer { http_base };
    change_routes(app, tx, id, |_| true);
}

/// Forgets one way to reach a machine, and its token. The last one stays: without it the machine
/// itself would be gone, which only [`remove`] does.
pub fn remove_route(app: &mut App, tx: &mut Tx, id: &str, route: &str) {
    let backend = app.get_mut::<Backend>();
    let Some(saved) = backend.catalog.get_mut(id).filter(|saved| saved.routes.len() > 1) else {
        return;
    };
    let Some(at) = saved.routes.iter().position(|known| known.address.id() == route) else {
        return;
    };
    let gone = saved.routes.remove(at).token(id).to_owned();
    // The one under the environment's id gives way to another in `change_routes`.
    if gone != id
        && let Ok(secrets) = backend.secrets.clone()
    {
        backend.write(move || {
            if let Err(error) = secrets.delete(&gone) {
                eprintln!("could not delete a saved token: {error}");
            }
        });
    }
    change_routes(app, tx, id, |entry| !entry.is_open_elsewhere(route));
}

/// Sets which route is tried first. `order` must name every route once.
pub fn reorder_routes(app: &mut App, tx: &mut Tx, id: &str, order: &[Arc<str>]) {
    let Some(saved) = app.get_mut::<Backend>().catalog.get_mut(id) else { return };
    let place = |route: &Route| order.iter().position(|id| **id == *route.address.id());
    let mut places: Vec<_> = saved.routes.iter().filter_map(place).collect();
    places.sort_unstable();
    places.dedup();
    if places.len() != saved.routes.len() || order.len() != saved.routes.len() {
        return;
    }
    saved.routes.sort_by_key(place);
    // The order is for the next try, so the open session goes on.
    change_routes(app, tx, id, |_| false);
}

pub fn add_connector(
    app: &mut App,
    tx: &mut Tx,
    id: &str,
    label: &str,
    connector: Box<dyn Connector>,
) {
    let open = app.get::<Backend>().entry(id).and_then(|entry| entry.info.environment.clone());
    add_entry(app, info(id, ConnectionKind::Custom, label, None, true), Some(connector));
    if let Some(environment) = open {
        disconnected(app, tx, id, &environment);
    }
    app.emit(tx, Changed);
}

pub fn set_enabled(app: &mut App, tx: &mut Tx, id: &str, enabled: bool) {
    let backend = app.get_mut::<Backend>();
    let Some(entry) = backend.entry_mut(id) else { return };
    if entry.info.enabled == enabled {
        return;
    }
    entry.info.enabled = enabled;
    let id = Arc::clone(&entry.info.id);
    if &*id == LOCAL || &*id == WSL {
        if enabled {
            start_server(app, &id);
        } else {
            let environment = entry.info.environment.clone();
            stop_server(app, tx, &id);
            removed(app, tx, &id, environment);
        }
        let settings = &mut app.get_mut::<Backend>().settings;
        let field = if &*id == LOCAL {
            &mut settings.local_environment_enabled
        } else {
            &mut settings.wsl_backend_enabled
        };
        *field = enabled;
        save_settings(app);
    } else {
        if let Some(connection) = &entry.connection {
            connection.enable(enabled);
        }
        let known = backend.catalog.environments.iter_mut();
        if let Some(saved) = known.into_iter().find(|saved| *saved.environment_id == *id) {
            saved.enabled = enabled;
            backend.save_catalog();
        }
    }
    app.emit(tx, Changed);
}

pub fn remove(app: &mut App, tx: &mut Tx, id: &str) {
    let backend = app.get_mut::<Backend>();
    let Some(entry) = backend.entry(id) else { return };
    if matches!(entry.info.kind, ConnectionKind::Local | ConnectionKind::Wsl) {
        return;
    }
    let (id, environment) = (Arc::clone(&entry.info.id), entry.info.environment.clone());
    // Dropping the connection closes it on its own thread.
    backend.entries.retain(|entry| entry.info.id != id);
    if let Some(saved) = backend.catalog.get(&id).cloned() {
        backend.catalog.environments.retain(|saved| *saved.environment_id != *id);
        backend.save_catalog();
        if let Ok(secrets) = backend.secrets.clone() {
            backend.write(move || {
                let id = &saved.environment_id;
                let own = saved.routes.iter().filter_map(|route| route.credential.as_ref());
                for token in own.chain([id]) {
                    if let Err(error) = secrets.delete(token) {
                        eprintln!("could not delete a saved token: {error}");
                    }
                }
            });
        }
    }
    if let Some(environment) = &environment {
        disconnected(app, tx, &id, environment);
    }
    removed(app, tx, &id, environment);
    app.emit(tx, Changed);
}

/// Everything that is still closing.
#[must_use = "the servers stop on their own, but only `wait` knows when"]
pub struct Shutdown(Vec<Receiver<()>>);

impl Shutdown {
    /// Blocks until all of it closed, or the quit limit passed.
    pub fn wait(self) {
        // Leaves time to clean up before the app is ended anyway.
        let until = Instant::now() + QUIT_LIMIT - Duration::from_millis(500);
        for closed in self.0 {
            let _ = closed.recv_timeout(until.saturating_duration_since(Instant::now()));
        }
        crate::ssh::clean_up();
    }
}

pub fn shutdown(app: &mut App) -> Shutdown {
    let backend = app.get_mut::<Backend>();
    // Anyone still waiting for a password hears no.
    backend.questions.clear();
    let mut closing = Vec::new();
    for entry in std::mem::take(&mut backend.entries) {
        closing.extend(entry.connection.map(|connection| connection.end()));
        closing.extend(entry.server.map(|server| server.process.stop()));
    }
    let (done, written) = channel();
    backend.write(move || {
        let _ = done.send(());
    });
    closing.push(written);
    app.environments.clear();
    Shutdown(closing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAR: &str = "https://far.example/";
    const NEAR: &str = "http://192.168.1.4:3773/";

    /// A window without a loop, so nothing connects, and its folder.
    fn app() -> (App, PathBuf) {
        let dir = std::env::temp_dir().join(format!("t3-state-{}", crate::random::hex::<8>()));
        let mut app = App::default();
        app.insert(Backend::new(Ok(Home::at(&dir))));
        (app, dir)
    }

    /// What pairing at `http_base` leaves behind.
    fn pair_at(app: &mut App, http_base: &str, token: &str) {
        let backend = app.get::<Backend>();
        let address = Address::Bearer { http_base: http_base.into() };
        let credential = backend.catalog.credential("one", &address);
        let route = Route { address, credential };
        backend.secrets.as_ref().unwrap().write(route.token("one"), token).unwrap();
        let (environment_id, label) = ("one".to_owned(), "Studio".to_owned());
        let paired = Saved { environment_id, label, enabled: true, routes: vec![route] };
        save(app, &mut Tx::default(), paired).unwrap();
    }

    fn routes(app: &App) -> Vec<String> {
        let entry = app.get::<Backend>().entry("one").expect("it is saved");
        entry.info.routes.iter().map(|route| route.address.clone()).collect()
    }

    /// The token of each saved route, as the next start of the app finds it.
    fn tokens(app: &App, dir: &PathBuf) -> Vec<Option<String>> {
        let backend = app.get::<Backend>();
        let (done, written) = channel();
        backend.write(move || done.send(()).unwrap());
        written.recv().unwrap();
        let secrets = backend.secrets.as_ref().unwrap();
        let saved = Catalog::load(&Home::at(dir));
        let routes = saved.get("one").map(|saved| saved.routes.clone()).unwrap_or_default();
        routes.iter().map(|route| secrets.read(route.token("one")).unwrap()).collect()
    }

    fn some(tokens: &[&str]) -> Vec<Option<String>> {
        tokens.iter().map(|token| Some((*token).to_owned())).collect()
    }

    #[test]
    fn pairing_a_known_machine_adds_a_route_with_its_own_token() {
        let (mut app, dir) = app();
        pair_at(&mut app, FAR, "far");
        pair_at(&mut app, NEAR, "near");
        assert_eq!(app.get::<Backend>().entries.len(), 1);
        assert_eq!(routes(&app), [NEAR, FAR]);
        assert_eq!(tokens(&app, &dir), some(&["near", "far"]));
        // At an address it has, only the token is new.
        pair_at(&mut app, FAR, "newer");
        assert_eq!(routes(&app), [NEAR, FAR]);
        assert_eq!(tokens(&app, &dir), some(&["near", "newer"]));

        let order = [FAR, NEAR].map(|base| Arc::from(base.trim_end_matches('/')));
        reorder_routes(&mut app, &mut Tx::default(), "one", &order);
        assert_eq!(routes(&app), [FAR, NEAR]);
        assert_eq!(tokens(&app, &dir), some(&["newer", "near"]));
        // An order from before a change does not lose the routes it does not name.
        reorder_routes(&mut app, &mut Tx::default(), "one", &order[..1]);
        assert_eq!(routes(&app), [FAR, NEAR]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_a_route_leaves_the_machine_and_a_token_for_older_versions() {
        let (mut app, dir) = app();
        let mut tx = Tx::default();
        pair_at(&mut app, FAR, "far");
        pair_at(&mut app, NEAR, "near");
        // This one had its token under the environment's id.
        remove_route(&mut app, &mut tx, "one", FAR.trim_end_matches('/'));
        assert_eq!(routes(&app), [NEAR]);
        assert_eq!(tokens(&app, &dir), some(&["near"]));
        let secrets = app.get::<Backend>().secrets.clone().unwrap();
        assert_eq!(secrets.read("one").unwrap().as_deref(), Some("near"));
        // The copy keeps up with a new token.
        pair_at(&mut app, NEAR, "nearer");
        assert_eq!(tokens(&app, &dir), some(&["nearer"]));
        assert_eq!(secrets.read("one").unwrap().as_deref(), Some("nearer"));

        remove_route(&mut app, &mut tx, "one", NEAR.trim_end_matches('/'));
        assert_eq!(routes(&app), [NEAR], "the last route goes only with the machine");
        assert_eq!(tokens(&app, &dir), some(&["nearer"]));

        remove(&mut app, &mut tx, "one");
        assert!(tokens(&app, &dir).is_empty());
        let left = std::fs::read_to_string(dir.join("userdata/rune-tokens.json")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(left, "{}");
    }
}
