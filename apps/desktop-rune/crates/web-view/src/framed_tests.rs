//! Runs framed pages in a real Chromium, which WebView2 is: `T3_CHROMIUM=/path/to/chrome-headless-shell
//! cargo test -p t3-web-view -- --ignored`.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::*;
use crate::Permissions;

type Heard = Rc<RefCell<Vec<Event>>>;
type Calls = Rc<RefCell<Vec<(String, String, Value, Answered)>>>;

struct Remote {
    calls: Calls,
    heard: Heard,
    without_rules: Rc<Cell<bool>>,
}

impl Browser for Remote {
    fn call(&self, session: &str, method: &str, params: Value, answered: Answered) {
        self.calls.borrow_mut().push((session.into(), method.into(), params, answered));
    }

    fn tell(&self, event: Event) {
        self.heard.borrow_mut().push(event);
    }

    fn pointer(&self) -> (f32, f32) {
        (1.0, 2.0)
    }

    fn no_rules(&self) {
        self.without_rules.set(true);
    }
}

/// A server on this machine that writes down what reaches it.
struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(page: impl Fn(u16) -> String) -> Self {
        let listener = TcpListener::bind("[::]:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (page, log) = (page(port), Arc::clone(&seen));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                answer(stream, &page, &log);
            }
        });
        Self { port, seen }
    }
}

fn answer(mut stream: TcpStream, page: &str, log: &Mutex<Vec<String>>) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
    let first = lines.next().unwrap_or_default();
    lines.take_while(|line| !line.is_empty()).for_each(drop);
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    let (kind, body) = match path.as_str() {
        "/api/assets/x/page.html?sig=1" => ("text/html", page),
        _ => ("text/plain", "from this machine"),
    };
    log.lock().unwrap().push(path);
    let length = body.len();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\n\
         Set-Cookie: session=1\r\nAccess-Control-Allow-Origin: *\r\n\
         Content-Security-Policy: sandbox allow-scripts\r\nConnection: close\r\n\r\n{body}"
    );
}

struct Chromium {
    process: Child,
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    folder: std::path::PathBuf,
    waiting: std::collections::HashMap<u64, Answered>,
    page: Rc<FramedPage>,
    calls: Calls,
    heard: Heard,
    without_rules: Rc<Cell<bool>>,
    woken: Arc<AtomicBool>,
    last: u64,
}

impl Chromium {
    fn open(framed: &Framed, arguments: &str) -> Self {
        let program = std::env::var("T3_CHROMIUM").expect("T3_CHROMIUM names a Chromium");
        let folder = std::env::temp_dir().join(format!("t3-framed-{}", rand_name()));
        // As Windows splits a command line: quotes hold a value together and go away.
        let mut quoted = false;
        let split = arguments.split(|letter| {
            quoted ^= letter == '"';
            letter == ' ' && !quoted
        });
        let mut process = Command::new(program)
            .args(["--remote-debugging-port=0", "--no-sandbox"])
            // WebView2 leaves the browser's own check of local addresses off.
            .arg("--disable-features=LocalNetworkAccessChecks,LocalNetworkAccessChecksWebSockets")
            .arg(format!("--user-data-dir={}", folder.display()))
            .args(split.filter(|it| !it.is_empty()).map(|it| it.replace('"', "")))
            .arg("about:blank")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stderr.take().unwrap()).lines();
        let address = lines
            .find_map(|line| Some(line.ok()?.split_once("ws://")?.1.to_owned()))
            .expect("the browser says where it listens");
        std::thread::spawn(move || lines.for_each(drop));
        let host = address.split('/').next().unwrap();
        let mut list = ureq::get(format!("http://{host}/json/list")).call().unwrap();
        let list = list.body_mut().read_to_string().unwrap();
        let targets: Value = serde_json::from_str(&list).unwrap();
        let target = targets.as_array().unwrap().iter().find(|it| it["type"] == "page").unwrap();
        let url = target["webSocketDebuggerUrl"].as_str().unwrap();
        let (socket, _) = tungstenite::connect(url).unwrap();
        let MaybeTlsStream::Plain(stream) = socket.get_ref() else { unreachable!() };
        stream.set_read_timeout(Some(Duration::from_millis(20))).unwrap();

        let (calls, heard) = (Calls::default(), Heard::default());
        let (without_rules, woken) = (Rc::new(Cell::new(false)), Arc::new(AtomicBool::new(false)));
        let remote = Remote {
            calls: Rc::clone(&calls),
            heard: Rc::clone(&heard),
            without_rules: Rc::clone(&without_rules),
        };
        let wake = {
            let woken = Arc::clone(&woken);
            Arc::new(move || woken.store(true, Ordering::SeqCst))
        };
        let page = FramedPage::new(Box::new(remote), framed, wake).unwrap();
        page.start();
        Self {
            process,
            socket,
            folder,
            waiting: Default::default(),
            page,
            calls,
            heard,
            without_rules,
            woken,
            last: 0,
        }
    }

    fn turn(&mut self) {
        let calls = std::mem::take(&mut *self.calls.borrow_mut());
        for (session, method, params, answered) in calls {
            self.last += 1;
            let mut call = json!({ "id": self.last, "method": method, "params": params });
            if !session.is_empty() {
                call["sessionId"] = session.into();
            }
            self.waiting.insert(self.last, answered);
            self.socket.send(Message::text(call.to_string())).unwrap();
        }
        if self.woken.swap(false, Ordering::SeqCst) {
            self.page.settle();
        }
        let Ok(Message::Text(text)) = self.socket.read() else { return };
        let mut said: Value = serde_json::from_str(text.as_str()).unwrap();
        if let Some(id) = said["id"].as_u64() {
            if let Some(answered) = self.waiting.remove(&id) {
                answered(said["result"].take());
            }
        } else {
            let session = said["sessionId"].as_str().unwrap_or_default().to_owned();
            let method = said["method"].as_str().unwrap_or_default();
            if EVENTS.contains(&method) {
                self.page.hear(&session, method, &said["params"]);
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&[Event]) -> bool) {
        let start = Instant::now();
        while !done(&self.heard.borrow()) {
            let heard = self.heard.borrow().clone();
            assert!(start.elapsed() < Duration::from_secs(20), "no {what}, only {heard:#?}");
            self.turn();
        }
    }

    fn for_a_while(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1200) {
            self.turn();
        }
    }

    fn input(&mut self, method: &str, params: Value) {
        self.page.browser.call("", method, params, Box::new(|_| {}));
        self.for_a_while();
    }

    fn mouse(&mut self, kind: &str, x: f32, button: &str) {
        let held = match (kind, button) {
            ("mousePressed", "left") => 1,
            ("mousePressed", "right") => 2,
            _ => 0,
        };
        let params = json!({
            "type": kind, "x": x, "y": 40, "button": button, "buttons": held, "clickCount": 1,
        });
        self.input("Input.dispatchMouseEvent", params);
    }
}

impl Drop for Chromium {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn rand_name() -> String {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    format!("{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::SeqCst))
}

fn framed(server: &Server, proof: Option<&str>) -> Framed {
    Framed {
        url: format!("http://127.0.0.1:{}/api/assets/x/page.html?sig=1#dark", server.port),
        title: "Page".into(),
        srcdoc: None,
        permissions: Permissions::default(),
        proof: proof.map(str::to_owned),
    }
}

fn said(heard: &[Event], text: &str) -> bool {
    heard.iter().any(|event| matches!(event, Event::Message(said) if said.contains(text)))
}

#[test]
#[ignore = "needs a Chromium"]
fn a_page_reaches_its_own_files_and_nothing_else_on_this_machine() {
    let server = Server::start(|port| {
        let hosts = [
            "127.0.0.1",
            "localhost",
            "localhost.",
            "a.localhost",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "0x7f.1",
            "0.0.0.0",
            "127.9.9.9",
            "2130706433",
            // An outside name that leads here.
            "localtest.me",
        ];
        let hosts: Vec<_> = hosts.iter().map(|host| format!("{host}:{port}")).collect();
        format!(
            "<!doctype html><script>
            const say = (...it) => parent.postMessage(it.join(' '), '*');
            const ask = (url) =>
              fetch(url, {{ mode: 'no-cors' }}).then(() => 'reached', () => 'refused');
            const dial = (url) => new Promise((done) => {{
              const socket = new WebSocket(url);
              socket.onopen = () => done('reached');
              socket.onerror = () => done('refused');
            }});
            const work = (url) => new Promise((done) => {{
              const code = `fetch('${{url}}', {{ mode: 'no-cors' }})
                .then(() => postMessage('reached'), () => postMessage('refused'))`;
              new Worker(URL.createObjectURL(new Blob([code]))).onmessage = (it) => done(it.data);
            }});
            (async () => {{
              let cookie;
              try {{ cookie = document.cookie; }} catch (error) {{ cookie = error.name; }}
              say('world', typeof t3, typeof webkit, cookie);
              const own = await fetch('/api/assets/x/data.txt').then((it) => it.text());
              say('own', own);
              say('outside', await ask('https://example.com/'));
              say('outside', await ask('http://example.com/'));
              for (const host of {hosts:?}) {{
                say('fetch', host, await ask(`http://${{host}}/api/orchestration`));
                say('socket', host, await dial(`ws://${{host}}/ws`));
                say('worker', host, await work(`http://${{host}}/worker`));
              }}
              say('done');
            }})();
            </script>"
        )
    });
    let mut browser = Chromium::open(&framed(&server, None), &browser_arguments().unwrap());
    browser.until("end", |heard| said(heard, "done"));
    let heard = browser.heard.borrow().clone();
    assert!(said(&heard, "world undefined undefined SecurityError"), "{heard:#?}");
    assert!(said(&heard, "own from this machine"), "{heard:#?}");
    assert!(!said(&heard, "outside refused"), "{heard:#?}");
    let reached = |event: &&Event| matches!(event, Event::Message(it) if it.contains("reached"));
    assert_eq!(heard.iter().filter(reached).count(), 2, "{heard:#?}");
    assert!(heard.iter().any(|event| matches!(event, Event::Loaded)));
    let seen = server.seen.lock().unwrap().clone();
    assert_eq!(seen, ["/api/assets/x/page.html?sig=1", "/api/assets/x/data.txt"]);
}

#[test]
#[ignore = "needs a Chromium"]
fn a_page_cannot_call_an_address_on_this_machine() {
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    udp.set_nonblocking(true).unwrap();
    tcp.set_nonblocking(true).unwrap();
    let (to, relay) = (udp.local_addr().unwrap().port(), tcp.local_addr().unwrap().port());
    let server = Server::start(move |_| {
        format!(
            "<!doctype html><script>
            const servers = [
              {{ urls: 'stun:127.0.0.1:{to}' }},
              {{ urls: 'turn:127.0.0.1:{relay}?transport=tcp', username: 'a', credential: 'b' }},
            ];
            (async () => {{
              const here = new RTCPeerConnection({{ iceServers: servers }});
              const there = new RTCPeerConnection();
              here.createDataChannel('');
              await here.setLocalDescription();
              await there.setRemoteDescription(here.localDescription);
              await there.setLocalDescription();
              await here.setRemoteDescription(there.localDescription);
              const candidate = 'candidate:1 1 udp 2122260223 127.0.0.1 {to} typ host';
              await here.addIceCandidate({{ candidate, sdpMid: '0' }});
              setTimeout(() => parent.postMessage('called', '*'), 3000);
            }})();
            </script>"
        )
    });
    let mut browser = Chromium::open(&framed(&server, None), &browser_arguments().unwrap());
    browser.until("call", |heard| said(heard, "called"));
    assert!(udp.recv_from(&mut [0; 64]).is_err());
    assert!(tcp.accept().is_err());
}

#[test]
#[ignore = "needs a Chromium"]
fn no_page_loads_in_a_browser_that_does_not_keep_to_the_rules() {
    let server = Server::start(|_| String::new());
    let rules = browser_arguments().unwrap();
    // As with a proxy of someone else's, with none for this machine, and with none at all.
    let ours = rules.split(' ').next().unwrap();
    let another = rules.replace(ours, &format!("--proxy-server=http://127.0.0.1:{}", server.port));
    let around = rules.replace("<-loopback>", "");
    let without = rules.replace(ours, "");
    let (with_calls, _) = rules.split_once("--force-webrtc").unwrap();
    for arguments in [&another, &around, &without, with_calls] {
        let mut browser = Chromium::open(&framed(&server, None), arguments);
        browser.until("refusal", |heard| matches!(heard, [Event::Failed { .. }, ..]));
        browser.for_a_while();
        assert!(browser.without_rules.get());
    }
    assert!(!server.seen.lock().unwrap().iter().any(|path| path.contains("api/assets")));
}

#[test]
#[ignore = "needs a Chromium"]
fn a_page_cannot_leave_its_address() {
    let leave = |how: &str| {
        let how = how.to_owned();
        Server::start(move |port| {
            let how = how.replace("PORT", &port.to_string());
            format!(
                "<!doctype html><script>
                setTimeout(() => {{ {how} }}, 300);
                setTimeout(() => parent.postMessage('still here', '*'), 900);
                </script>"
            )
        })
    };
    for how in [
        "location.href = 'https://example.com/'",
        "top.location = 'https://example.com/'",
        "location.href = 'http://127.0.0.1:PORT/api/assets/x/other.html'",
    ] {
        let server = leave(how);
        let mut browser = Chromium::open(&framed(&server, None), &browser_arguments().unwrap());
        browser.until(how, |heard| said(heard, "still here"));
        assert!(!server.seen.lock().unwrap().iter().any(|path| path.contains("other")));
    }
    // This one is not a request. WebView2 asks about it, and here it ends the page.
    let server = leave("location.href = 'data:text/html,hello'");
    let mut browser = Chromium::open(&framed(&server, None), &browser_arguments().unwrap());
    browser.until("end", |heard| heard.iter().any(|it| matches!(it, Event::Failed { .. })));
}

#[test]
#[ignore = "needs a Chromium"]
fn a_tool_app_proves_itself_and_talks_over_its_port() {
    let page = |proof: &str| {
        let proof = proof.to_owned();
        Server::start(move |_| {
            format!(
                "<!doctype html><script>
                const {{ port1, port2 }} = new MessageChannel();
                port1.onmessage = ({{ data }}) => {{
                  if ('alive' in data) port1.postMessage({{ alive: data.alive }});
                  if ('message' in data) parent.postMessage({{ echo: data.message }}, '*');
                }};
                const hello = {{ t3: 't3-mcp-app-document', proof: '{proof}' }};
                parent.postMessage(hello, '*', [port2]);
                parent.postMessage('ready', '*');
                </script>"
            )
        })
    };
    let server = page("right");
    let mut browser =
        Chromium::open(&framed(&server, Some("right")), &browser_arguments().unwrap());
    browser.until("first message", |heard| said(heard, "ready"));
    browser.page.run("t3Send({\"number\":7})");
    browser.until("echo", |heard| said(heard, "{\"echo\":{\"number\":7}}"));

    let server = page("wrong");
    let mut browser =
        Chromium::open(&framed(&server, Some("right")), &browser_arguments().unwrap());
    let gone = |heard: &[Event]| heard.iter().any(|it| matches!(it, Event::Gone(Gone::Missing)));
    browser.until("refusal", gone);
    assert!(!said(&browser.heard.borrow(), "ready"));
}

#[test]
#[ignore = "needs a Chromium"]
fn only_the_person_s_own_input_counts() {
    let server = Server::start(|_| {
        "<!doctype html><style>body{margin:0;font:20px/80px monospace}
        #box{position:absolute;left:300px;top:0;width:100px;height:80px;overflow:auto}</style>
        <p id=text style='margin:0'>Hello there</p><div id=box><div style='height:900px'></div></div>
        <script>
        text.click();
        dispatchEvent(new PointerEvent('pointerdown'));
        onclick = () => getSelection().selectAllChildren(text);
        parent.postMessage('faked', '*');
        </script>"
            .to_owned()
    });
    let mut browser = Chromium::open(&framed(&server, None), &browser_arguments().unwrap());
    browser.until("page", |heard| said(heard, "faked"));
    browser.for_a_while();
    assert!(browser.page.last_used().is_none());
    browser.mouse("mouseMoved", 350.0, "none");
    assert!(browser.page.takes_wheel());
    browser.mouse("mouseMoved", 60.0, "none");
    assert!(!browser.page.takes_wheel());
    browser.mouse("mousePressed", 60.0, "left");
    browser.mouse("mouseReleased", 60.0, "left");
    assert!(browser.page.last_used().is_some());
    browser.mouse("mousePressed", 60.0, "right");
    let picked = |heard: &[Event]| {
        heard.iter().any(|it| matches!(it, Event::Selection(text, _) if text == "Hello there"))
    };
    browser.until("selection", picked);
    assert!(browser.page.last_used().is_none());
    let escape = json!({ "type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27 });
    browser.input("Input.dispatchKeyEvent", escape);
    assert!(browser.heard.borrow().iter().any(|it| matches!(it, Event::Escape)));
}

#[test]
#[ignore = "needs a Chromium"]
fn offline_document_loads_without_fetching_assets_or_running_scripts() {
    let server = Server::start(|_| String::new());
    let html = format!(
        r#"<h1>Preview</h1><img src="http://127.0.0.1:{}/api/assets/x/data.txt">
        <script>parent.postMessage("ran", "*")</script>"#,
        server.port
    );
    let page = Framed::document("index.html".into(), html);
    let mut browser = Chromium::open(&page, &browser_arguments().unwrap());
    browser.until("document", |heard| heard.iter().any(|e| matches!(e, Event::Loaded)));
    browser.page.run(r#"
        const frame = document.querySelector("iframe");
        const locked = frame.getAttribute("sandbox") === "" && !frame.hasAttribute("src")
          && frame.srcdoc.includes("<h1>Preview</h1>") && frame.srcdoc.includes("default-src 'none'")
          && frame.contentDocument === null && typeof t3Send === "undefined";
        webkit.messageHandlers.t3.postMessage(JSON.stringify({kind:"message", data:locked}));
    "#);
    browser.until("sandbox", |heard| said(heard, "true"));
    assert!(!said(&browser.heard.borrow(), "ran"));
    assert!(server.seen.lock().unwrap().is_empty());
}
