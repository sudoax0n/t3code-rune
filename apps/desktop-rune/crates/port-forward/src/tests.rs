//! Against a stand-in for the server's ticket and tunnel routes. Its localhost is this computer's.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{sleep, spawn};
use std::time::Duration;

use t3_cloud::Signer;
use t3_core::intent::Disconnected;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::{Message, WebSocket};

use super::*;

const SECOND: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq)]
enum Manner {
    Open,
    /// Another machine, where nothing listens on any port.
    Elsewhere,
    /// The tunnel is turned off.
    Off,
}

struct Server {
    base: String,
    tickets: Arc<AtomicUsize>,
}

impl Server {
    fn start(manner: Manner) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let tickets = Arc::new(AtomicUsize::new(0));
        let given = Arc::clone(&tickets);
        spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let given = Arc::clone(&given);
                spawn(move || answer(stream, manner, &given));
            }
        });
        Self { base, tickets }
    }

    fn route(&self) -> Arc<Route> {
        Route::new(self.base.clone(), Signer::bearer("token"))
    }

    fn access(&self) -> Arc<Access> {
        let access = Arc::new(Access::default());
        access.set(Some(self.route()));
        access
    }
}

fn answer(mut stream: TcpStream, manner: Manner, tickets: &AtomicUsize) {
    let mut start = [0; 4];
    loop {
        match stream.peek(&mut start).unwrap() {
            0 => return,
            4 => break,
            _ => sleep(Duration::from_millis(1)),
        }
    }
    if start == *b"POST" {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap().to_lowercase();
        assert!(head.starts_with("post /api/auth/websocket-ticket/media "));
        assert!(head.contains("authorization: bearer token"));
        let ticket = tickets.fetch_add(1, Ordering::SeqCst);
        let expires = t3_store::Timestamp::now().plus(300_000).to_iso();
        let body = format!(r#"{{"ticket":"ticket {ticket}","expiresAt":"{expires}"}}"#);
        let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: application/json";
        write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
        return;
    }
    let mut upstream = None;
    #[allow(clippy::result_large_err, reason = "the signature is tungstenite's")]
    let dial = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        let url = Url::parse(&format!("http://server{}", request.uri())).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(url.path(), "/api/preview/tunnel");
        assert!(query["wsTicket"].starts_with("ticket "));
        let refuse = |status: u16, header: &str| {
            let refusal = tungstenite::http::Response::builder().status(status).header(header, "1");
            Err(refusal.body(None).unwrap())
        };
        if manner == Manner::Off {
            return refuse(403, "x-t3-tunnel-disabled");
        }
        let port: u16 = query["port"].parse().unwrap();
        if manner == Manner::Open {
            upstream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).ok();
        }
        if upstream.is_none() {
            return refuse(404, "x-t3-tunnel-port-refused");
        }
        Ok(response)
    };
    let Ok(socket) = tungstenite::accept_hdr(stream, dial) else { return };
    relay(socket, upstream.unwrap());
}

/// As the server does it: either end closing ends both.
fn relay(mut socket: WebSocket<TcpStream>, mut upstream: TcpStream) {
    let blocks = |error: &tungstenite::Error| matches!(error, tungstenite::Error::Io(e) if e.kind() == ErrorKind::WouldBlock);
    socket.get_ref().set_nonblocking(true).unwrap();
    upstream.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
    let mut buffer = vec![0; 16 * 1024];
    loop {
        match socket.read() {
            Ok(Message::Binary(bytes)) => upstream.write_all(&bytes).unwrap(),
            Ok(_) => {}
            Err(error) if blocks(&error) => {}
            Err(_) => return,
        }
        let read = match upstream.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                continue;
            }
            Err(_) => 0,
        };
        let mut sent = if read == 0 {
            socket.close(None)
        } else {
            socket.write(Message::binary(buffer[..read].to_vec()))
        };
        while sent.as_ref().is_ok_and(|()| true) || sent.as_ref().is_err_and(blocks) {
            sent = socket.flush();
            if sent.is_ok() {
                break;
            }
            sleep(Duration::from_millis(1));
        }
        if read == 0 {
            return;
        }
    }
}

/// A dev server whose every connection is served by `serve`.
fn dev_server(serve: fn(TcpStream)) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    spawn(move || {
        listener.incoming().map_while(Result::ok).for_each(|it| drop(spawn(move || serve(it))))
    });
    port
}

fn echo(mut stream: TcpStream) {
    let mut from = stream.try_clone().unwrap();
    let _ = std::io::copy(&mut from, &mut stream);
}

fn dial(port: u16) -> TcpStream {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream.set_read_timeout(Some(20 * SECOND)).unwrap();
    stream
}

fn says(stream: &mut TcpStream, words: &str) {
    stream.write_all(words.as_bytes()).unwrap();
    let mut heard = vec![0; words.len()];
    stream.read_exact(&mut heard).unwrap();
    assert_eq!(heard, words.as_bytes());
}

fn is_over(stream: &mut TcpStream) -> bool {
    match stream.read(&mut [0]) {
        Ok(read) => read == 0,
        Err(error) => !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    }
}

#[test]
fn many_connections_at_once_share_a_ticket_and_keep_their_bytes() {
    let server = Server::start(Manner::Open);
    let forward = Listener::start(server.access(), dev_server(echo)).unwrap();
    let port = forward.local;
    let clients: Vec<_> = (0_u8..40)
        .map(|n| {
            spawn(move || {
                let mut stream = dial(port);
                let sent: Vec<u8> = (0..400_000_u32).map(|at| at as u8 ^ n).collect();
                let (mut writer, all) = (stream.try_clone().unwrap(), sent.clone());
                spawn(move || writer.write_all(&all).unwrap());
                let mut heard = vec![0; sent.len()];
                stream.read_exact(&mut heard).unwrap();
                assert!(heard == sent, "connection {n} got other bytes back");
            })
        })
        .collect();
    clients.into_iter().for_each(|client| client.join().unwrap());
    assert_eq!(server.tickets.load(Ordering::SeqCst), 1);
}

#[test]
fn a_client_that_is_done_sending_still_gets_a_late_answer() {
    let late = |mut stream: TcpStream| {
        stream.read_exact(&mut [0; 4]).unwrap();
        for part in [&b"first "[..], b"second"] {
            sleep(SECOND / 2);
            stream.write_all(part).unwrap();
        }
    };
    let forward = Listener::start(Server::start(Manner::Open).access(), dev_server(late)).unwrap();
    let mut stream = dial(forward.local);
    stream.write_all(b"ask.").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut heard = String::new();
    stream.read_to_string(&mut heard).unwrap();
    assert_eq!(heard, "first second");
}

#[test]
fn a_client_that_left_a_silent_server_is_let_go() {
    let silent = |mut stream: TcpStream| drop(stream.read_to_end(&mut Vec::new()));
    let server = Server::start(Manner::Open);
    let forward = Listener::start(server.access(), dev_server(silent)).unwrap();
    let mut stream = dial(forward.local);
    stream.shutdown(Shutdown::Write).unwrap();
    // The tunnel answers pings all along.
    stream.set_read_timeout(Some(5 * SECOND)).unwrap();
    assert!(is_over(&mut stream));
}

#[test]
fn a_slow_client_gets_everything_of_a_server_that_closed() {
    let page = |mut stream: TcpStream| {
        stream.write_all(&vec![7; 8_000_000]).unwrap();
    };
    let forward = Listener::start(Server::start(Manner::Open).access(), dev_server(page)).unwrap();
    let mut stream = dial(forward.local);
    sleep(SECOND);
    let mut heard = Vec::new();
    stream.read_to_end(&mut heard).unwrap();
    assert_eq!(heard.len(), 8_000_000);
}

#[test]
fn a_forward_waits_for_its_machine_and_goes_on_with_the_new_connection() {
    let first = Server::start(Manner::Open);
    let access = first.access();
    let forward = Listener::start(Arc::clone(&access), dev_server(echo)).unwrap();
    says(&mut dial(forward.local), "before");

    access.set(None);
    let port = forward.local;
    let waiting = spawn(move || says(&mut dial(port), "while away"));
    sleep(SECOND / 2);
    let second = Server::start(Manner::Open);
    access.set(Some(second.route()));
    waiting.join().unwrap();
    says(&mut dial(forward.local), "after");
    assert_eq!(second.tickets.load(Ordering::SeqCst), 1);
}

#[test]
fn stopping_ends_open_connections_and_frees_the_port() {
    let server = Server::start(Manner::Open);
    let forward = Listener::start(server.access(), dev_server(echo)).unwrap();
    let mut stream = dial(forward.local);
    says(&mut stream, "hello");
    let port = forward.local;
    drop(forward);
    assert!(is_over(&mut stream));
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
}

#[test]
fn waiting_for_a_route_counts_towards_the_connection_limit() {
    let forward = Listener::start(Arc::default(), 3000).unwrap();
    let waiting: Vec<_> = (0..forward::MOST_CONNECTIONS).map(|_| dial(forward.local)).collect();
    let mut excess = dial(forward.local);
    excess.set_read_timeout(Some(2 * SECOND)).unwrap();
    assert!(is_over(&mut excess));
    drop(forward);
    for mut client in waiting {
        assert!(is_over(&mut client));
    }
}

#[test]
fn a_port_that_is_dead_there_closes_the_connection() {
    let server = Server::start(Manner::Elsewhere);
    let forward = Listener::start(server.access(), 1).unwrap();
    assert!(is_over(&mut dial(forward.local)));
}

#[test]
fn the_same_port_is_used_only_when_nothing_here_answers_on_it() {
    let access = Server::start(Manner::Open).access();
    let free = {
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        held.local_addr().unwrap().port()
    };
    let forward = Listener::start(Arc::clone(&access), free).unwrap();
    assert_eq!(forward.local, free);
    assert_ne!(Listener::start(Arc::clone(&access), free).unwrap().local, free);

    let Ok(six) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else { return };
    let port = six.local_addr().unwrap().port();
    assert_ne!(Listener::start(access, port).unwrap().local, port);
}

#[test]
fn tells_this_computer_from_another() {
    assert_eq!(Server::start(Manner::Open).route().leads_here(), Ok(true));
    assert_eq!(Server::start(Manner::Elsewhere).route().leads_here(), Ok(false));
    assert_eq!(Server::start(Manner::Off).route().leads_here(), Err(Refusal::Denied));
}

#[test]
fn quitting_or_removing_a_machine_closes_clients_waiting_for_reconnection() {
    let mut app = App::default();
    register(&mut app);
    let tx = &mut Tx::default();
    for quit in [false, true] {
        let machine = Machine::default();
        let listener = Listener::start(Arc::clone(&machine.access), 3000).unwrap();
        app.get_mut::<Ports>().machines.insert("gone".into(), machine);
        let port = keep(&mut app, tx, "gone".into(), 3000, listener).local;
        let mut waiting = dial(port);
        waiting.set_read_timeout(Some(SECOND)).unwrap();
        sleep(SECOND / 10);
        if quit {
            stop_all(&mut app);
        } else {
            app.emit(tx, Disconnected("gone".into()));
        }
        assert!(find(&app, "gone", 3000).is_none());
        assert!(is_over(&mut waiting));
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }
}

#[test]
fn only_web_addresses_on_the_machines_own_localhost_are_forwarded() {
    for (url, port) in [
        ("http://localhost:5173/a?b#c", Some(5173)),
        ("http://dev.localhost.:5173/a", Some(5173)),
        ("http://[::ffff:127.0.0.1]:8080", Some(8080)),
        ("https://127.0.0.1", Some(443)),
        ("http://[::1]:8080", Some(8080)),
        ("http://0.0.0.0:3000", Some(3000)),
        ("http://192.168.1.4:3000", None),
        ("https://localhost.example.com", None),
        ("ftp://localhost:21", None),
        ("mailto:me@localhost", None),
    ] {
        assert_eq!(web_port(url), port, "{url}");
    }
    assert_eq!(moved("https://0.0.0.0:3000/a?b#c", 4100), "https://localhost:4100/a?b#c");
}

#[test]
fn a_browser_dials_only_the_port_its_handshake_approved_and_dropping_it_revokes_access() {
    let server = Server::start(Manner::Open);
    let port = dev_server(echo);
    let listener = Listener::browser(
        server.access(),
        Box::new(move |mut socket| {
            let mut proof = [0; 4];
            socket.read_exact(&mut proof)?;
            Ok((proof == *b"view").then_some(port))
        }),
    )
    .unwrap();
    let mut refused = dial(listener.local);
    refused.write_all(b"nope").unwrap();
    assert!(is_over(&mut refused));
    assert_eq!(server.tickets.load(Ordering::SeqCst), 0);
    let mut client = dial(listener.local);
    client.write_all(b"view").unwrap();
    let mut response = [0; 10];
    client.read_exact(&mut response).unwrap();
    assert_eq!(response, [5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    says(&mut client, "the other machine");
    drop(listener);
    assert!(is_over(&mut client));
}
