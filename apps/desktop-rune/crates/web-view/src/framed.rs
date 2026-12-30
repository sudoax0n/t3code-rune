//! A framed page in a Chromium web view, held to its rules over the browser's DevTools protocol.
//!
//! The browser runs with [`browser_arguments`], so all it loads comes through [`relay`], which
//! reaches nothing on this machine or its network. That is checked before each page. The page's own file often is
//! on this machine, so the app reads what is under the server's page addresses and hands it over.
//! Our scripts run in a world of their own, as they do on the Mac.

use crate::relay;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use ureq::Agent;

use crate::{Event, Framed, Gone, origin, read_note, selected_text, shell_script};

/// What it hears from the browser.
pub const EVENTS: [&str; 5] = [
    "Fetch.requestPaused",
    "Page.frameNavigated",
    "Runtime.bindingCalled",
    "Runtime.executionContextCreated",
    "Target.attachedToTarget",
];

/// The name of the world our scripts run in, and in it of the function they tell us things with.
const OURS: &str = "t3";
/// An address on this machine, which a browser that does not ask the relay for it could reach.
pub const CLOSED: &str = "http://127.84.51.67:47951/";
const ADD_SCRIPT: &str = "Page.addScriptToEvaluateOnNewDocument";
const TURNED_AWAY: &str = "net::ERR_SOCKS_CONNECTION_FAILED";
const NO_RULES: &str = "The rules for this page could not be set up";
const MOST_BYTES: u64 = 256 * 1024 * 1024;
const LIMIT: Duration = Duration::from_secs(60);

/// How the browser has to be started. The relay is its only way out: by itself it finds no address,
/// not even this machine's, and it makes no calls to other browsers (WebRTC), which go around a
/// proxy. `None` when there is no relay.
pub fn browser_arguments() -> Option<String> {
    Some(relay_arguments(relay::port()?))
}

pub fn relay_arguments(port: u16) -> String {
    format!(
        "--proxy-server=socks5://t3-relay:{port} --proxy-bypass-list=\"<-loopback>\" \
         --host-resolver-rules=\"MAP t3-relay 127.0.0.1,MAP * ~NOTFOUND\" \
         --force-webrtc-ip-handling-policy=disable_non_proxied_udp"
    )
}

/// Runs `then` in our own document once the browser has no way to call from here, and says so when
/// it has one.
const WITHOUT_CALLS: &str = r#"(then) => {
  const call = new RTCPeerConnection();
  const end = (closed) => {
    clearTimeout(late);
    call.onicecandidate = null;
    call.close();
    if (closed) then();
    else globalThis.t3(JSON.stringify({ kind: "calls" }));
  };
  const late = setTimeout(() => end(false), 5000);
  call.onicecandidate = ({ candidate }) => {
    if (candidate === null) end(true);
    else if (candidate.candidate !== "") end(false);
  };
  call.createDataChannel("");
  call.setLocalDescription();
}"#;

pub fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or_default()
}

type Answered = Box<dyn FnOnce(Value)>;

/// The web view the page runs in.
pub trait Browser {
    /// Calls a DevTools method. `session` is empty for the page itself, and names a frame or a
    /// worker with a process of its own. `answered` gets null when the call failed.
    fn call(&self, session: &str, method: &str, params: Value, answered: Answered);
    fn tell(&self, event: Event);
    /// The pointer in the window's points.
    fn pointer(&self) -> (f32, f32);
    /// The rules do not hold here.
    fn no_rules(&self);
}

struct Loaded {
    session: String,
    request: String,
    answer: Option<Answer>,
}

struct Answer {
    status: u16,
    headers: Vec<Value>,
    body: Vec<u8>,
}

pub struct FramedPage {
    browser: Box<dyn Browser>,
    /// The one address the page may show, without its fragment.
    page: String,
    /// Where our own document around it says it is. The server never hears of it.
    shell: String,
    /// What the addresses of page files start with.
    files: String,
    in_every_frame: String,
    in_shell: String,
    /// The browser's ids for our own document, our world in it, and the page's frame.
    top: RefCell<String>,
    world: Cell<Option<i64>>,
    shell_loaded: Cell<bool>,
    frame: RefCell<Option<String>>,
    loads: (Sender<Loaded>, Receiver<Loaded>),
    wake: Arc<dyn Fn() + Send + Sync>,
    last_used: Cell<Option<Instant>>,
    takes_wheel: Cell<bool>,
}

impl FramedPage {
    /// `wake` asks for a call of [`Self::settle`] and comes from any thread.
    pub fn new(
        browser: Box<dyn Browser>,
        framed: &Framed,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Rc<Self>> {
        let files = format!("{}api/assets/", origin(&framed.url)?);
        // Only our own document has this address. The browser may still be putting up the one that
        // says the closed address was not found.
        let shell = format!("{files}t3-frame");
        let bridge =
            "globalThis.webkit={messageHandlers:{t3:{postMessage:(note)=>globalThis.t3(note)}}};";
        let mut in_every_frame = format!("{bridge}{}", include_str!("activity.js"));
        if framed.proof.is_none() {
            in_every_frame.push_str(include_str!("selection.js"));
        }
        let in_shell = format!(
            "if(location.href==={})addEventListener(\"DOMContentLoaded\",()=>\
             ({WITHOUT_CALLS})(()=>{{{}}}));",
            json!(shell),
            shell_script(framed)
        );
        Some(Rc::new(Self {
            browser,
            page: without_fragment(&framed.url).to_owned(),
            shell,
            files,
            in_every_frame,
            in_shell,
            top: RefCell::default(),
            shell_loaded: Cell::new(false),
            world: Cell::new(None),
            frame: RefCell::default(),
            loads: mpsc::channel(),
            wake,
            last_used: Cell::new(None),
            takes_wheel: Cell::new(false),
        }))
    }

    /// The page only loads once the browser is known to keep to the rules.
    pub fn start(self: &Rc<Self>) {
        self.call("", "Page.enable", json!({}));
        let (this, before) = (Rc::downgrade(self), relay::checks());
        let checked = move |answer: Value| {
            let Some(this) = this.upgrade() else { return };
            if answer["errorText"] != TURNED_AWAY || relay::checks() == before {
                this.browser.no_rules();
                return this.fail(NO_RULES);
            }
            *this.top.borrow_mut() = answer["frameId"].as_str().unwrap_or_default().to_owned();
            this.prepare("");
            let later = Rc::downgrade(&this);
            // The answer says that all before it is in place too, and a document that loads sooner
            // goes without.
            let ready = move |answer: Value| {
                let Some(this) = later.upgrade() else { return };
                if answer["identifier"].is_null() {
                    return this.fail(NO_RULES);
                }
                this.call("", "Page.navigate", json!({ "url": this.shell }));
            };
            let script = json!({ "source": this.in_shell, "worldName": OURS });
            this.browser.call("", ADD_SCRIPT, script, Box::new(ready));
        };
        self.browser.call("", "Page.navigate", json!({ "url": CLOSED }), Box::new(checked));
    }

    /// Whether our own document may go to `url`.
    pub fn may_open(&self, url: &str) -> bool {
        url == CLOSED || url == self.shell
    }

    /// Whether the page's frame may go to `url`.
    pub fn may_show(&self, url: &str) -> bool {
        without_fragment(url) == self.page
    }

    pub fn run(&self, script: &str) {
        if let Some(world) = self.world.get() {
            self.call("", "Runtime.evaluate", json!({ "expression": script, "contextId": world }));
        }
    }

    pub fn last_used(&self) -> Option<Instant> {
        self.last_used.get()
    }

    /// Whether what is under the pointer scrolls or zooms with the wheel.
    pub fn takes_wheel(&self) -> bool {
        self.takes_wheel.get()
    }

    /// Hears one of [`EVENTS`].
    pub fn hear(&self, session: &str, event: &str, params: &Value) {
        match event {
            "Fetch.requestPaused" => self.load(session, params),
            "Runtime.bindingCalled" => self.note(session, params),
            "Runtime.executionContextCreated" => {
                let context = &params["context"];
                let is_top = context["auxData"]["frameId"] == **self.top.borrow();
                if session.is_empty() && is_top && context["name"] == OURS {
                    self.world.set(context["id"].as_i64());
                }
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                let is_page = self.frame.borrow().as_deref() == frame["id"].as_str();
                // A web view that let it go somewhere without asking.
                if is_page && !frame["url"].as_str().is_some_and(|url| self.may_show(url)) {
                    self.fail("The page went to another address");
                }
            }
            // It waits until our scripts are in place.
            "Target.attachedToTarget" => {
                let Some(session) = params["sessionId"].as_str() else { return };
                if params["targetInfo"]["type"] == "iframe" {
                    self.prepare(session);
                }
                self.call(session, "Runtime.runIfWaitingForDebugger", json!({}));
            }
            _ => {}
        }
    }

    /// Hands the browser what has been read since.
    pub fn settle(&self) {
        while let Ok(Loaded { session, request, answer }) = self.loads.1.try_recv() {
            match answer {
                Some(answer) => self.fulfil(&session, &request, &answer),
                None => self.refuse(&session, &request, "Failed"),
            }
        }
    }

    fn call(&self, session: &str, method: &str, params: Value) {
        self.browser.call(session, method, params, Box::new(|_| {}));
    }

    fn fail(&self, message: &str) {
        self.browser.tell(Event::Failed { url: self.page.clone(), message: message.to_owned() });
    }

    fn prepare(&self, session: &str) {
        self.call(session, "Page.enable", json!({}));
        self.call(session, "Runtime.enable", json!({}));
        let bridge = json!({ "name": OURS, "executionContextName": OURS });
        self.call(session, "Runtime.addBinding", bridge);
        let script = json!({ "source": self.in_every_frame, "worldName": OURS });
        self.call(session, ADD_SCRIPT, script);
        let patterns = json!([
            { "urlPattern": "*", "resourceType": "Document" },
            { "urlPattern": format!("{}*", self.files) },
        ]);
        self.call(session, "Fetch.enable", json!({ "patterns": patterns }));
        let attach = json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true });
        self.call(session, "Target.setAutoAttach", attach);
    }

    /// Our own document loads once and stays, and so does the page in it. Frames in the page go
    /// where they like, within the rules.
    fn load(&self, session: &str, params: &Value) {
        let Some(request) = params["requestId"].as_str() else { return };
        let url = without_fragment(params["request"]["url"].as_str().unwrap_or_default());
        let frame = params["frameId"].as_str().unwrap_or_default();
        if params["resourceType"] == "Document" {
            if frame == *self.top.borrow() {
                if url != self.shell || self.shell_loaded.replace(true) {
                    return self.refuse(session, request, "Aborted");
                }
                let headers = vec![header("content-type", "text/html; charset=utf-8")];
                let body = crate::SHELL.as_bytes().to_vec();
                return self.fulfil(session, request, &Answer { status: 200, headers, body });
            }
            let is_page = self.frame.borrow_mut().get_or_insert_with(|| frame.to_owned()) == frame;
            if is_page && !self.may_show(url) {
                return self.refuse(session, request, "Aborted");
            }
        }
        if !url.starts_with(&self.files) {
            return self.call(session, "Fetch.continueRequest", json!({ "requestId": request }));
        }
        if params["request"]["method"] != "GET" {
            return self.refuse(session, request, "AccessDenied");
        }
        let range = params["request"]["headers"].as_object().and_then(|headers| {
            let range = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("range"))?;
            range.1.as_str().map(str::to_owned)
        });
        let (send, wake) = (self.loads.0.clone(), Arc::clone(&self.wake));
        let (session, request, url) = (session.to_owned(), request.to_owned(), url.to_owned());
        let read = move || {
            let answer = read(&url, range.as_deref()).ok();
            let _ = send.send(Loaded { session, request, answer });
            wake();
        };
        // Without a thread the request stays open, as one to a server that never answers.
        let _ = std::thread::Builder::new().name("page-file".into()).spawn(read);
    }

    fn refuse(&self, session: &str, request: &str, why: &str) {
        let params = json!({ "requestId": request, "errorReason": why });
        self.call(session, "Fetch.failRequest", params);
    }

    fn fulfil(&self, session: &str, request: &str, answer: &Answer) {
        let params = json!({
            "requestId": request,
            "responseCode": answer.status,
            "responseHeaders": answer.headers,
            "body": STANDARD.encode(&answer.body),
        });
        self.call(session, "Fetch.fulfillRequest", params);
    }

    /// Only our own document speaks for the page. What the frames in it say is about input.
    fn note(&self, session: &str, params: &Value) {
        let Some(note) = params["payload"].as_str().filter(|_| params["name"] == OURS) else {
            return;
        };
        let Some((kind, data)) = read_note(note) else { return };
        let world = params["executionContextId"].as_i64();
        let is_top = session.is_empty() && world.is_some() && world == self.world.get();
        let event = match (kind.as_str(), is_top) {
            ("active", _) => return self.last_used.set(Some(Instant::now())),
            ("wheel", _) => return self.takes_wheel.set(data == true),
            ("selection", false) => {
                // Choosing a passage does not give the page permission to open a link.
                self.last_used.set(None);
                let Some(text) = selected_text(&data) else { return };
                Event::Selection(text.to_owned(), self.browser.pointer())
            }
            ("escape", _) => Event::Escape,
            ("calls", true) => {
                self.browser.no_rules();
                return self.fail(NO_RULES);
            }
            ("message", true) => Event::Message(data.to_string()),
            ("loaded", true) => Event::Loaded,
            ("gone", true) if data == "navigated" => Event::Gone(Gone::Navigated),
            ("gone", true) => Event::Gone(Gone::Missing),
            _ => return,
        };
        self.browser.tell(event);
    }
}

fn header(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value })
}

/// Reads a page file from the server, and from nowhere the server points to.
fn read(url: &str, range: Option<&str>) -> Result<Answer, ureq::Error> {
    let agent = Agent::from(
        Agent::config_builder()
            .timeout_global(Some(LIMIT))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .accept_encoding("identity")
            .build(),
    );
    let mut request = agent.get(url);
    if let Some(range) = range {
        request = request.header("range", range);
    }
    let mut answer = request.call()?;
    if answer.status().is_redirection() {
        return Err(ureq::Error::StatusCode(answer.status().as_u16()));
    }
    // A cookie would sign the page in, and the rest belongs to the connection that brought it.
    let left_out = ["set-cookie", "content-length", "transfer-encoding", "connection"];
    let headers = answer.headers().iter();
    let headers = headers.filter(|(name, _)| !left_out.contains(&name.as_str()));
    let headers =
        headers.filter_map(|(name, value)| Some(header(name.as_str(), value.to_str().ok()?)));
    Ok(Answer {
        status: answer.status().as_u16(),
        headers: headers.collect(),
        body: answer.body_mut().with_config().limit(MOST_BYTES).read_to_vec()?,
    })
}

#[cfg(test)]
#[path = "framed_tests.rs"]
mod tests;
