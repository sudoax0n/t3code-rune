//! Receive a single remote sign-in on this computer. Only the server exchanges the code.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use url::Url;

const PATH: &str = "/auth/callback";
const LIMIT: usize = 16_384;
const RECEIVED: &str = r#"<!doctype html>
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>T3 Code Rune</title>
<style>
body { font-family: system-ui, sans-serif; margin: 0; min-height: 90vh; display: grid; place-items: center }
main { max-width: 360px; padding: 32px }
h1 { font-size: 24px }
p { line-height: 1.6; opacity: .75 }
</style>
<main><h1>Return to T3 Code Rune</h1>
<p>Your sign-in response has been received. T3 Code Rune is finishing the connection. You can close this tab.</p></main>"#;

struct Request {
    port: u16,
    state: String,
}

fn single(url: &Url, name: &str) -> Option<String> {
    let mut values = url.query_pairs().filter(|(key, _)| key == name);
    let (_, value) = values.next()?;
    (!value.is_empty() && values.next().is_none()).then(|| value.into_owned())
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|it| it.is_ascii_alphanumeric() || matches!(it, b'-' | b'_'))
}

impl Request {
    fn parse(value: &str) -> Option<Self> {
        if value.len() > LIMIT {
            return None;
        }
        let url = Url::parse(value).ok()?;
        if url.scheme() != "https"
            || url.host_str() != Some("auth.openai.com")
            || url.port().is_some()
            || url.path() != "/api/accounts/authorize"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let redirect = single(&url, "redirect_uri")?;
        let port = Url::parse(&redirect).ok()?.port()?;
        let state = single(&url, "state")?;
        let challenge = single(&url, "code_challenge")?;
        let client = single(&url, "client_id")?;
        if port == 0
            || redirect != format!("http://127.0.0.1:{port}{PATH}")
            || !(16..=128).contains(&state.len())
            || !identifier(&state)
            || single(&url, "response_type")? != "code"
            || single(&url, "code_challenge_method")? != "S256"
            || challenge.len() != 43
            || !identifier(&challenge)
            || !(client == "dynamic_agent_client"
                || client.strip_prefix("oaiapp_").is_some_and(identifier))
        {
            return None;
        }
        Some(Self { port, state })
    }

    fn callback(&self, path: &str) -> Option<String> {
        let (route, query) = path.split_once('?')?;
        if route != PATH || query.contains('#') {
            return None;
        }
        let value = format!("http://127.0.0.1:{}{path}", self.port);
        if value.len() > LIMIT {
            return None;
        }
        let url = Url::parse(&value).ok()?;
        if single(&url, "state")? != self.state {
            return None;
        }
        let mut results = url.query_pairs().filter(|(key, _)| key == "code" || key == "error");
        if results.next()?.1.is_empty() || results.next().is_some() {
            return None;
        }
        if url.query_pairs().any(|(key, _)| key == "client_id")
            && !single(&url, "client_id")?.strip_prefix("oaiapp_").is_some_and(identifier)
        {
            return None;
        }
        Some(value)
    }

    fn read(&self, stream: &mut TcpStream, live: &Weak<()>) -> Option<String> {
        stream.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
        let mut bytes = [0; LIMIT + 8192];
        let mut size = 0;
        let start = Instant::now();
        while live.strong_count() > 0 && start.elapsed() < Duration::from_secs(2) {
            let read = stream.read(&mut bytes[size..]).ok()?;
            if read == 0 {
                return None;
            }
            size += read;
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut request = httparse::Request::new(&mut headers);
            if request.parse(&bytes[..size]).ok()?.is_partial() {
                continue;
            }
            if request.method != Some("GET") {
                return None;
            }
            let host = format!("127.0.0.1:{}", self.port);
            let mut hosts = request.headers.iter().filter(|h| h.name.eq_ignore_ascii_case("Host"));
            if hosts.next()?.value != host.as_bytes() || hosts.next().is_some() {
                return None;
            }
            return self.callback(request.path?);
        }
        None
    }

    fn receive(self, listener: TcpListener, live: Weak<()>) -> Option<String> {
        let until = Instant::now() + Duration::from_secs(300);
        while live.strong_count() > 0 && Instant::now() < until {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(75));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let callback = self.read(&mut stream, &live);
            if live.strong_count() == 0 || Instant::now() >= until {
                break;
            }
            let (status, message) = if callback.is_some() {
                ("200 OK", RECEIVED)
            } else {
                ("400 Bad Request", "This response does not belong to the active sign-in.")
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{message}"
            );
            if callback.is_some() {
                return callback;
            }
        }
        None
    }
}

/// Dropping the account's handle cancels the listener, including on disconnect.
pub(super) fn listen(
    url: &str,
    done: impl FnOnce(Weak<()>, Option<String>) + Send + 'static,
) -> Option<Arc<()>> {
    let request = Request::parse(url)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, request.port)).ok()?;
    listener.set_nonblocking(true).ok()?;
    let handle = Arc::new(());
    let live = Arc::downgrade(&handle);
    std::thread::Builder::new()
        .name("sign-in".into())
        .spawn(move || {
            let answer = request.receive(listener, live.clone());
            if live.strong_count() > 0 {
                done(live, answer);
            }
        })
        .ok()?;
    Some(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    const STATE: &str = "a1b2c3d4e5f6g7h8";

    fn authorization(port: u16) -> String {
        format!(
            "https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client&redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback&response_type=code&state={STATE}&code_challenge_method=S256&code_challenge={}",
            "a".repeat(43)
        )
    }

    #[test]
    fn only_the_expected_sign_in_can_choose_a_loopback_port() {
        let valid = authorization(55222);
        assert!(Request::parse(&valid).is_some());
        for bad in [
            valid.replace("127.0.0.1", "0.0.0.0"),
            valid.replace("auth.openai.com", "example.com"),
            valid.replace("callback", "other"),
            format!("{valid}&state={STATE}"),
        ] {
            assert!(Request::parse(&bad).is_none());
        }
    }

    #[test]
    fn cancelling_the_flow_releases_the_port_without_a_callback() {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = socket.local_addr().unwrap();
        socket.set_nonblocking(true).unwrap();
        let request = Request::parse(&authorization(addr.port())).unwrap();
        let handle = Arc::new(());
        let live = Arc::downgrade(&handle);
        let worker = std::thread::spawn(move || request.receive(socket, live));
        drop(handle);
        assert!(worker.join().unwrap().is_none());
        assert!(TcpListener::bind(addr).is_ok());
    }

    #[test]
    fn unrelated_requests_cannot_finish_or_consume_the_sign_in() {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = socket.local_addr().unwrap();
        socket.set_nonblocking(true).unwrap();
        let request = Request::parse(&authorization(addr.port())).unwrap();
        let handle = Arc::new(());
        let live = Arc::downgrade(&handle);
        let worker = std::thread::spawn(move || request.receive(socket, live));
        let visit = |path: &str| {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(stream, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };
        let path = format!("{PATH}?state={STATE}&code=example");
        for bad in [
            path.replace(STATE, "wrong"),
            path.replace(PATH, "/other"),
            format!("{path}&code=x"),
            format!("{path}&error=x"),
            format!("{path}&state={STATE}"),
        ] {
            assert!(visit(&bad).starts_with("HTTP/1.1 400"));
        }
        assert!(visit(&path).starts_with("HTTP/1.1 200"));
        assert_eq!(worker.join().unwrap(), Some(format!("http://{addr}{path}")));
        assert!(TcpStream::connect(addr).is_err());
    }
}
