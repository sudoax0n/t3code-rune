//! The SOCKS relay resolves public names itself and keeps pages off this machine and its LAN.
//! Only an authenticated remote browser may also ask for a port on its own environment.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::rules;

const LIMIT: Duration = Duration::from_secs(10);
/// An address on this machine that only the framed browser asks for.
const CHECK: (IpAddr, u16) = (IpAddr::V4(Ipv4Addr::new(127, 84, 51, 67)), 47951);
static CHECKS: AtomicUsize = AtomicUsize::new(0);

/// The port it listens on, from the first call until the app ends.
pub fn port() -> Option<u16> {
    static PORT: OnceLock<Option<u16>> = OnceLock::new();
    *PORT.get_or_init(|| start().ok())
}

/// How often a browser asked for the closed address here.
pub fn checks() -> usize {
    CHECKS.load(Ordering::SeqCst)
}

fn start() -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let each = move || {
        for browser in listener.incoming().flatten() {
            // Without a thread the connection closes, as from a server that is gone.
            let _ = thread("page-relay", move || drop(serve(browser)));
        }
    };
    thread("page-relays", each)?;
    Ok(port)
}

fn thread(name: &str, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(run).map(drop)
}

fn serve(mut browser: TcpStream) -> io::Result<()> {
    let (host, port) = request(&mut browser, None)?;
    outside(browser, &host, port)
}

fn outside(mut browser: TcpStream, host: &str, port: u16) -> io::Result<()> {
    const DONE: u8 = 0;
    const NOT_ALLOWED: u8 = 2;
    let server = connect(host, port);
    let answer = if server.is_ok() { DONE } else { NOT_ALLOWED };
    browser.write_all(&[5, answer, 0, 1, 0, 0, 0, 0, 0, 0])?;
    let server = server?;
    server.set_nodelay(true)?;
    browser.set_read_timeout(None)?;
    let (from, to) = (browser.try_clone()?, server.try_clone()?);
    thread("page-relay-up", move || pass(&from, &to))?;
    pass(&server, &browser);
    Ok(())
}

/// A separate browser partition for one machine. Its credentials never go to the page.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Proxy {
    pub environment: t3_core::EnvironmentId,
    pub port: u16,
    pub password: String,
}

impl Proxy {
    pub fn forget(&self) {
        #[cfg(windows)]
        crate::win::forget_proxy(self);
    }
}

pub fn proxy_supported() -> bool {
    #[cfg(target_os = "macos")]
    return crate::mac::proxy_supported();
    #[cfg(not(target_os = "macos"))]
    cfg!(windows)
}

pub fn proxy_handshake(
    app: &t3_core::App,
    password: String,
) -> impl Fn(&TcpStream) -> io::Result<Option<u16>> + Send + Sync + use<> {
    #[cfg(windows)]
    let handle = app.handle.clone();
    #[cfg(not(windows))]
    let _ = app;
    move |stream| {
        let mut browser = stream.try_clone()?;
        #[cfg(windows)]
        {
            // Chromium does not offer SOCKS credentials. Only a network process belonging to
            // the WebView2 environment launched for this listener may even start a handshake.
            let id = password.clone();
            let handle = handle.as_ref().ok_or(ErrorKind::PermissionDenied)?;
            let port = stream.local_addr()?.port();
            let pid = crate::win::client_pid(stream).ok_or(ErrorKind::PermissionDenied)?;
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            handle.update(move |_: &mut t3_core::App, tx| {
                tx.live_only();
                let _ = sender.send(crate::win::owns(port, id, pid));
            });
            if receiver.recv_timeout(LIMIT) != Ok(true) {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        let secret = (!cfg!(windows)).then_some(password.as_str());
        let (host, port) = request(&mut browser, secret)?;
        if loopback(&host) {
            browser.set_read_timeout(None)?;
            return Ok(Some(port));
        }
        // Public resources use the framed browser's DNS and address checks. These connections
        // never reach the tunnel or a service on this computer.
        outside(browser, &host, port)?;
        Ok(None)
    }
}

fn loopback(host: &str) -> bool {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost"
        || name.ends_with(".localhost")
        || name.parse::<IpAddr>().is_ok_and(|ip| {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        })
}

fn request(browser: &mut TcpStream, password: Option<&str>) -> io::Result<(String, u16)> {
    browser.set_read_timeout(Some(LIMIT))?;
    browser.set_nodelay(true)?;
    let [5, ways] = read(browser)? else { return Err(ErrorKind::InvalidData.into()) };
    let mut methods = vec![0; ways.into()];
    browser.read_exact(&mut methods)?;
    let method = if password.is_some() { 2 } else { 0 };
    if !methods.contains(&method) {
        browser.write_all(&[5, 255])?;
        return Err(ErrorKind::PermissionDenied.into());
    }
    browser.write_all(&[5, method])?;
    if let Some(password) = password {
        let [1] = read(browser)? else { return Err(ErrorKind::InvalidData.into()) };
        let user = name(browser)?;
        let key = name(browser)?;
        if user != "rune" || key != password || key.is_empty() {
            browser.write_all(&[1, 1])?;
            return Err(ErrorKind::PermissionDenied.into());
        }
        browser.write_all(&[1, 0])?;
    }
    let [5, 1, 0, kind] = read(browser)? else { return Err(ErrorKind::InvalidData.into()) };
    let host = match kind {
        1 => Ipv4Addr::from(read::<4>(browser)?).to_string(),
        3 => name(browser)?,
        4 => Ipv6Addr::from(read::<16>(browser)?).to_string(),
        _ => return Err(ErrorKind::InvalidData.into()),
    };
    let port = u16::from_be_bytes(read(browser)?);
    if host.is_empty() || port == 0 {
        browser.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0])?;
        return Err(ErrorKind::InvalidData.into());
    }
    Ok((host, port))
}

fn name(browser: &mut TcpStream) -> io::Result<String> {
    let [length] = read(browser)?;
    let mut name = vec![0; length.into()];
    browser.read_exact(&mut name)?;
    String::from_utf8(name).map_err(|_| ErrorKind::InvalidData.into())
}

fn read<const N: usize>(from: &mut TcpStream) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn pass(mut from: &TcpStream, mut to: &TcpStream) {
    if io::copy(&mut from, &mut to).is_ok() {
        // The other way may still have something to say.
        let _ = to.shutdown(Shutdown::Write);
    } else {
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
    }
}

fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    if host.parse() == Ok(CHECK.0) && port == CHECK.1 {
        CHECKS.fetch_add(1, Ordering::SeqCst);
    }
    let mut problem = io::Error::from(ErrorKind::PermissionDenied);
    if rules::is_local_name(host) {
        return Err(problem);
    }
    for address in (host, port).to_socket_addrs()? {
        if !rules::is_outside(address.ip()) {
            continue;
        }
        match TcpStream::connect_timeout(&address, LIMIT) {
            // This machine can have an outside address too.
            Ok(server) if server.local_addr()?.ip() == server.peer_addr()?.ip() => {}
            Ok(server) => return Ok(server),
            Err(error) => problem = error,
        }
    }
    Err(problem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_connects_to_nothing_on_this_machine() {
        let here = TcpListener::bind("0.0.0.0:0").unwrap();
        here.set_nonblocking(true).unwrap();
        let port = here.local_addr().unwrap().port();
        // A machine's own name leads to the machine.
        let own = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
        for host in ["localhost", "127.0.0.1", "::ffff:127.0.0.1", "0.0.0.0", own.trim()] {
            let mut browser = TcpStream::connect(("127.0.0.1", super::port().unwrap())).unwrap();
            browser.write_all(&[5, 1, 0]).unwrap();
            assert_eq!(read(&mut browser).unwrap(), [5, 0]);
            browser.write_all(&[5, 1, 0, 3, host.len() as u8]).unwrap();
            browser.write_all(host.as_bytes()).unwrap();
            browser.write_all(&port.to_be_bytes()).unwrap();
            let [5, answer, ..] = read::<10>(&mut browser).unwrap() else { panic!("no answer") };
            assert_ne!(answer, 0, "{host}");
        }
        assert!(here.accept().is_err());
    }

    #[test]
    fn credentials_are_required_before_a_browser_can_name_a_port() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let request_from = |data: &[u8]| {
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            client.write_all(data).unwrap();
            client.shutdown(Shutdown::Write).unwrap();
            request(&mut server, Some("secret"))
        };
        assert!(request_from(&[5, 1, 0]).is_err());
        assert!(request_from(b"\x05\x01\x02\x01\x04rune\x03bad").is_err());
        let host = request_from(
            b"\x05\x01\x02\x01\x04rune\x06secret\x05\x01\x00\x03\x09localhost\x1f\x90",
        )
        .unwrap();
        assert_eq!(host, ("localhost".into(), 8080));
        for host in
            ["localhost.", "Dev.LOCALHOST", "127.0.0.2", "::1", "::ffff:127.0.0.1", "0.0.0.0", "::"]
        {
            assert!(loopback(host), "{host}");
        }
        for host in [
            "localhost.example.org",
            "otherlocalhost",
            "10.0.0.1",
            "169.254.169.254",
            "example.org",
        ] {
            assert!(!loopback(host), "{host}");
        }
    }
}
