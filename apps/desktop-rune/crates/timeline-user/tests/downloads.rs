//! How often a picture is downloaded, counted by a stand-in for its server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rune::{AppSpec, Cx, Env, Runtime, col};
use serde_json::{Value, json};
use t3_core::intent::PictureSent;
use t3_core::{App, Environment, ThreadRef};
use t3_store::{Attachment, EnvironmentForgotten};
use t3_timeline_user::{Media, Picture, Source, image, natural_size, thumbnail, thumbnail_side};
use tungstenite::Message;

const SIZE: [f32; 2] = [120.0, 60.0];

/// Names no earlier run has used, as what is on disk outlives the test.
fn new_name() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    format!("{now}-{}", LAST.fetch_add(1, SeqCst))
}

/// The tests share a folder on disk, which one of them empties.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(|failed| failed.into_inner())
}

fn png() -> Vec<u8> {
    rune::image::encode_png_rgba8(40, 20, &[90; 40 * 20 * 4]).unwrap()
}

#[derive(Clone)]
struct Server {
    http: String,
    socket: String,
    asked: Arc<AtomicUsize>,
    downloads: Arc<AtomicUsize>,
    revision: Arc<Mutex<&'static str>>,
}

impl Server {
    fn start() -> Self {
        let (http, socket) =
            (TcpListener::bind("127.0.0.1:0").unwrap(), TcpListener::bind("127.0.0.1:0").unwrap());
        let server = Self {
            http: format!("http://{}", http.local_addr().unwrap()),
            socket: format!("ws://{}/ws", socket.local_addr().unwrap()),
            asked: Arc::default(),
            downloads: Arc::default(),
            revision: Arc::new(Mutex::new("first")),
        };
        let downloads = server.downloads.clone();
        std::thread::spawn(move || {
            for stream in http.incoming() {
                let (mut stream, downloads) = (stream.unwrap(), downloads.clone());
                std::thread::spawn(move || {
                    let _ = stream.read(&mut [0; 4096]);
                    downloads.fetch_add(1, SeqCst);
                    let body = png();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(&[head.as_bytes(), &body].concat());
                });
            }
        });
        let answers = server.clone();
        std::thread::spawn(move || {
            for stream in socket.incoming() {
                let answers = answers.clone();
                std::thread::spawn(move || answers.answer(stream.unwrap()));
            }
        });
        server
    }

    fn answer(&self, stream: std::net::TcpStream) {
        let mut socket = tungstenite::accept(stream).unwrap();
        while let Ok(message) = socket.read() {
            let Message::Text(frame) = message else { continue };
            let request: Value = serde_json::from_str(&frame).unwrap();
            if request["tag"] != "assets.createUrl" {
                continue;
            }
            self.asked.fetch_add(1, SeqCst);
            let value = json!({
                "relativeUrl": "/api/assets/signed/picture.png",
                "expiresAt": 9e15,
                "imageDimensions": { "width": 40, "height": 20 },
                "fileRevision": *self.revision.lock().unwrap(),
            });
            let exit = json!({ "_tag": "Success", "value": value });
            let reply = json!({ "_tag": "Exit", "requestId": request["id"], "exit": exit });
            let _ = socket.send(Message::text(reply.to_string()));
        }
    }

    /// Addresses asked for, and pictures downloaded.
    fn counts(&self) -> (usize, usize) {
        (self.asked.load(SeqCst), self.downloads.load(SeqCst))
    }
}

struct Shown(Option<Source>);

/// A window that draws `source`, as after a restart: nothing is in memory.
fn open(server: Option<&Server>, source: Option<&Source>) -> Runtime<App> {
    let view = |app: &App, _: &mut Cx<App>| {
        let shown = app.get::<Shown>().0.clone();
        col().children(
            shown.map(|it| thumbnail(app, &Media::image("shown", it, "Shown"), SIZE, 0.0)),
        )
    };
    let shown = Shown(source.cloned());
    let app = rune::App::new(AppSpec::new("Pictures", (400.0, 300.0), App::default, view));
    let handle = app.handle();
    let connected = server.map(|server| Environment {
        label: "Server".into(),
        http_base: server.http.clone(),
        access_token: String::new(),
        client: t3_rpc::Client::connect(&server.socket, |_| {}).unwrap(),
    });
    let app = app.init(move || {
        let mut app = App::default();
        app.handle = Some(handle);
        t3_store::register(&mut app);
        t3_ui::register(&mut app);
        t3_documents::register(&mut app);
        t3_timeline_user::register(&mut app);
        app.insert(shown);
        app.environments.extend(connected.map(|connected| ("server".into(), connected)));
        app
    });
    app.headless_runtime((400.0, 300.0), Env::new(true, 1.0))
}

fn until(rt: &mut Runtime<App>, done: impl Fn(&App) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        rt.frame(1.0 / 60.0);
        if done(&rt.state) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

fn is_drawn(app: &App, source: &Source) -> bool {
    matches!(image(app, source, Some(thumbnail_side(SIZE))), Picture::Ready(_))
}

fn attachment(id: &str) -> Source {
    let file = Attachment { id: id.into(), name: "shown.png".into(), ..Attachment::default() };
    Source::attachment(&"server".into(), &file)
}

fn file(path: &str) -> Source {
    Source::media_file(&ThreadRef { environment: "server".into(), thread: "t".into() }, path)
}

#[test]
fn a_picture_is_downloaded_once_and_then_read_from_disk() {
    let _alone = alone();
    let (server, source) = (Server::start(), attachment(&new_name()));
    let mut rt = open(Some(&server), Some(&source));
    assert!(until(&mut rt, |app| is_drawn(app, &source)));
    // Another size, as when the picture is laid out anew.
    assert!(until(&mut rt, |app| matches!(image(app, &source, Some(90.0)), Picture::Ready(_))));
    assert_eq!(server.counts(), (1, 1));
    assert_eq!(natural_size(&rt.state, &source), Some([40.0, 20.0]));

    let mut offline = open(None, Some(&source));
    assert!(until(&mut offline, |app| is_drawn(app, &source)));
    assert_eq!(server.counts(), (1, 1));
}

#[test]
fn a_file_is_downloaded_again_only_when_it_changed() {
    let _alone = alone();
    let (server, source) = (Server::start(), file(&format!("/tmp/{}.png", new_name())));
    for (revision, counts) in [("first", (1, 1)), ("first", (2, 1)), ("second", (3, 2))] {
        *server.revision.lock().unwrap() = revision;
        let mut rt = open(Some(&server), Some(&source));
        assert!(until(&mut rt, |app| is_drawn(app, &source)));
        assert_eq!(server.counts(), counts, "{revision}");
    }
}

#[test]
fn a_sent_picture_is_not_downloaded() {
    let _alone = alone();
    let (server, id) = (Server::start(), new_name());
    let source = attachment(&id);
    let mut rt = open(Some(&server), None);
    rt.update(|app, tx| {
        let (environment, id) = ("server".into(), id.as_str().into());
        app.emit(tx, PictureSent { environment, id, bytes: png().into() });
        app.insert(Shown(Some(source.clone())));
    });
    assert!(until(&mut rt, |app| is_drawn(app, &source)));
    assert_eq!(server.counts(), (0, 0));
}

#[test]
fn removing_a_machine_deletes_its_pictures() {
    let _alone = alone();
    let (server, source) = (Server::start(), attachment(&new_name()));
    let mut rt = open(Some(&server), Some(&source));
    assert!(until(&mut rt, |app| is_drawn(app, &source)));
    rt.update(|app, tx| app.emit(tx, EnvironmentForgotten("server".into())));
    let folder = t3_prefs::state_dir().join("chat-pictures");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "other users cannot read the pictures");
    }
    let is_empty = |_: &App| files(&folder) == 0;
    assert!(until(&mut rt, is_empty));
}

fn files(folder: &Path) -> usize {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|it| if it.path().is_dir() { files(&it.path()) } else { 1 }).sum()
}
