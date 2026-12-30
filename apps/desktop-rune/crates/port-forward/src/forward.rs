//! A port on this computer that leads to one on another machine. It listens on 127.0.0.1 and
//! nowhere else.

use std::io::{ErrorKind, Read, Result, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use polling::{Event, Events, Poller};
use tungstenite::{Bytes, Message};

use crate::owner;
use crate::tunnel::{Access, Socket, lock, tcp};

/// More are closed at once, so a page hammering the port cannot pile up tunnels.
pub(super) const MOST_CONNECTIONS: usize = 64;
const FREE_PORT_TRIES: usize = 8;
/// A listener on this computer answers at once. Windows takes seconds to say that none does.
const ANSWER_LIMIT: Duration = Duration::from_millis(200);
/// A relay drops a silent connection, and a dead link has no other sign.
const IDLE_BEFORE_PING: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 25 });
const PING_LIMIT: Duration = Duration::from_secs(15);
/// A client that is done sending may still wait for its answer. The tunnel cannot pass on that it
/// is done, and a client that is gone looks the same, so silence decides.
const HALF_CLOSED_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });

const CLIENT: usize = 0;
const TUNNEL: usize = 1;

type Handshake = dyn Fn(&TcpStream) -> Result<Option<u16>> + Send + Sync;

enum Destination {
    Port(u16),
    Browser(Box<Handshake>),
}

struct Shared {
    access: Arc<Access>,
    destination: Destination,
    stopped: AtomicBool,
    open: Mutex<Vec<Weak<Connection>>>,
}

struct Connection {
    client: TcpStream,
    poller: Poller,
}

/// Stops listening and ends its connections when dropped.
pub struct Listener {
    pub local: u16,
    shared: Arc<Shared>,
    poller: Arc<Poller>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    /// Listens on the same port when it is free here, else on another.
    pub fn start(access: Arc<Access>, remote: u16) -> Result<Self> {
        Self::listen(access, bind(remote)?, Destination::Port(remote))
    }

    pub fn browser(access: Arc<Access>, handshake: Box<Handshake>) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        Self::listen(access, listener, Destination::Browser(handshake))
    }

    fn listen(
        access: Arc<Access>,
        listener: TcpListener,
        destination: Destination,
    ) -> Result<Self> {
        listener.set_nonblocking(true)?;
        let local = listener.local_addr()?.port();
        let poller = Arc::new(Poller::new()?);
        let open = Mutex::default();
        let shared =
            Arc::new(Shared { access, destination, stopped: AtomicBool::new(false), open });
        let (theirs, waker) = (Arc::clone(&shared), Arc::clone(&poller));
        let thread = std::thread::Builder::new()
            .name("t3-port-forward".into())
            .spawn(move || accept(&listener, &waker, &theirs))?;
        Ok(Self { local, shared, poller, thread: Some(thread) })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.access.stop(&self.shared.stopped);
        let _ = self.poller.notify();
        for connection in lock(&self.shared.open).iter().filter_map(Weak::upgrade) {
            // Also close clients still waiting for a ticket or handshake.
            let _ = connection.client.shutdown(Shutdown::Both);
            let _ = connection.poller.notify();
        }
        // It only ever waits for the poller. After this the port is free again.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn bind(port: u16) -> Result<TcpListener> {
    let answers = |ip: IpAddr, port| TcpStream::connect_timeout(&(ip, port).into(), ANSWER_LIMIT);
    // `localhost` also names ::1, where a server here would go on answering in the forward's
    // place. On a Mac the port can be bound beside a server here that listens on every address.
    let taken = [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()]
        .into_iter()
        .any(|ip| answers(ip, port).is_ok());
    if !taken && let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
        return Ok(listener);
    }
    // Held until one is kept, so the system does not hand them out again.
    let mut rejected = Vec::new();
    for _ in 0..FREE_PORT_TRIES {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        if answers(Ipv6Addr::LOCALHOST.into(), listener.local_addr()?.port()).is_err() {
            return Ok(listener);
        }
        rejected.push(listener);
    }
    Err(ErrorKind::AddrInUse.into())
}

fn accept(listener: &TcpListener, poller: &Poller, shared: &Arc<Shared>) {
    // SAFETY: the listener outlives this call and is removed from the poller below.
    if unsafe { poller.add(listener, Event::readable(CLIENT)) }.is_err() {
        return;
    }
    let mut events = Events::new();
    while !shared.stopped.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((client, _)) => {
                let _ = serve(client, shared);
                continue;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            // Out of files, for example. The connection stays in line.
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
        events.clear();
        let waited = poller
            .modify(listener, Event::readable(CLIENT))
            .and_then(|()| poller.wait(&mut events, None));
        if waited.is_err() {
            break;
        }
    }
    let _ = poller.delete(listener);
}

/// Reserve the slot before allocating a poller or starting a thread.
fn serve(client: TcpStream, shared: &Arc<Shared>) -> Result<()> {
    let mut open = lock(&shared.open);
    open.retain(|it| it.strong_count() > 0);
    if open.len() >= MOST_CONNECTIONS || shared.stopped.load(Ordering::SeqCst) {
        return Ok(());
    }
    let connection = Arc::new(Connection { client, poller: Poller::new()? });
    open.push(Arc::downgrade(&connection));
    drop(open);
    let shared = Arc::clone(shared);
    std::thread::Builder::new().name("t3-port-forward".into()).spawn(move || {
        let _ = connect(&connection, &shared);
    })?;
    Ok(())
}

fn connect(Connection { client, poller }: &Connection, shared: &Shared) -> Result<()> {
    let remote = match &shared.destination {
        Destination::Port(port) if owner::is_mine(client) => *port,
        Destination::Port(_) => return Ok(()),
        Destination::Browser(handshake) => {
            let Some(port) = handshake(client)? else { return Ok(()) };
            port
        }
    };
    let opened = shared.access.dial(remote, &shared.stopped);
    if matches!(shared.destination, Destination::Browser(_)) {
        // SOCKS must only report success after the other machine has connected.
        let reply = if opened.is_ok() { 0 } else { 5 };
        let mut reply_to = client;
        reply_to.write_all(&[5, reply, 0, 1, 0, 0, 0, 0, 0, 0])?;
    }
    let Ok(mut tunnel) = opened else { return Ok(()) };
    client.set_nodelay(true)?;
    client.set_nonblocking(true)?;
    let stream = tcp(&tunnel)?;
    stream.set_nonblocking(true)?;
    // SAFETY: both sockets outlive the poller's use of them and are removed below.
    unsafe {
        poller.add(client, Event::none(CLIENT))?;
        if let Err(error) = poller.add(stream, Event::none(TUNNEL)) {
            poller.delete(client)?;
            return Err(error);
        }
    }
    let carried = carry(client, &mut tunnel, poller, &shared.stopped);
    let _ = poller.delete(client);
    let _ = poller.delete(tcp(&tunnel)?);
    let _ = tunnel.close(None);
    let _ = tunnel.flush();
    carried
}

fn would_block<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}

/// Passes bytes both ways until either end is gone. Each way reads on only once what it read is
/// written, so a slow end slows the other instead of filling memory.
fn carry(
    mut client: &TcpStream,
    tunnel: &mut Socket,
    poller: &Poller,
    stopped: &AtomicBool,
) -> Result<()> {
    let mut events = Events::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut for_client = Bytes::new();
    // When the client was done, or the last bytes for it since.
    let mut client_done = None::<Instant>;
    let mut heard = Instant::now();
    let mut pinged = None::<Instant>;
    while !stopped.load(Ordering::SeqCst) {
        let mut moved = false;
        // TLS can hold decrypted data the poller cannot see, so this reads until nothing is left.
        if for_client.is_empty() {
            match tunnel.read() {
                Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                Ok(Message::Close(_)) | Err(_) => return Ok(()),
                Ok(message) => {
                    (heard, pinged, moved) = (Instant::now(), None, true);
                    if let Message::Binary(bytes) = message {
                        for_client = bytes;
                    }
                }
            }
        }
        if !for_client.is_empty()
            && let Some(written) = would_block(client.write(&for_client))?
        {
            if written == 0 {
                return Ok(());
            }
            client_done = client_done.map(|_| Instant::now());
            for_client = for_client.slice(written..);
            moved = true;
        }
        let unsent = match tunnel.flush() {
            Ok(()) => false,
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => true,
            Err(_) => return Ok(()),
        };
        if !unsent
            && client_done.is_none()
            && let Some(read) = would_block(client.read(&mut buffer))?
        {
            if read == 0 {
                client_done = Some(Instant::now());
            } else {
                // A blocked write is buffered until the next flush.
                match tunnel.write(Message::binary(buffer[..read].to_vec())) {
                    Ok(()) => {}
                    Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => return Ok(()),
                }
                moved = true;
            }
        }
        if moved {
            continue;
        }
        // A client that broke off is reported to the poller again and again, whatever it is asked.
        if let Some(error) = client.take_error()? {
            return Err(error);
        }

        // Nothing is read from the tunnel while the client has to catch up, so its silence then
        // says nothing.
        let now = Instant::now();
        let mut limit = client_done.map(|done| done + HALF_CLOSED_LIMIT);
        if limit.is_some_and(|at| at <= now) {
            return Ok(());
        }
        if for_client.is_empty() {
            let deadline = match pinged {
                Some(at) => at + PING_LIMIT,
                None => heard + IDLE_BEFORE_PING,
            };
            if deadline <= now {
                if pinged.is_some() {
                    return Ok(());
                }
                let _ = tunnel.write(Message::Ping(Bytes::new()));
                pinged = Some(now);
                continue;
            }
            limit = Some(limit.map_or(deadline, |at| at.min(deadline)));
        }
        let reads = client_done.is_none() && !unsent;
        // Do not rearm an idle socket. Even an empty interest can wake on hangup.
        if reads || !for_client.is_empty() {
            poller.modify(client, Event::new(CLIENT, reads, !for_client.is_empty()))?;
        }
        if for_client.is_empty() || unsent {
            poller.modify(tcp(tunnel)?, Event::new(TUNNEL, for_client.is_empty(), unsent))?;
        }
        events.clear();
        poller.wait(&mut events, limit.map(|at| at - now))?;
    }
    Ok(())
}
