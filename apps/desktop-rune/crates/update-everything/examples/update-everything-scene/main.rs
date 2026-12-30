//! The update line, its dialog and a whole run over stand-in servers in this process:
//! `cargo run -p t3-update-everything --example update-everything-scene -- --realtime --at 3 --snap out.png`.
//! `--script` presses its buttons. `APP=available`, `ready` or `downloading` offers this app,
//! `VERSION` sets its version and `NOTES` names a Markdown file with its release notes.
//! `ONLY=app` leaves out what else could be updated, `FAIL=1` has the first update of one server
//! fail, `AWAY` is how many seconds a server takes to restart and `HOME_DIR` keeps what this app
//! saves, to start it twice. `WIDTH` and `SIDEBAR` set the sizes.

mod server;

use rune::{Cx, El, Tx, col, el, row, text};
use server::Machine;
use t3_backend::{ConnectionEvents, Connector, Failure, Link, OnClose};
use t3_core::session::Session;
use t3_core::{App, Environment, demo};
use t3_desktop::UpdateStatus;
use t3_ui::font;

const LATER: &[&str] = &["codex", "claudeAgent"];

fn given(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn number(name: &str, otherwise: f32) -> f32 {
    given(name).and_then(|value| value.parse().ok()).unwrap_or(otherwise)
}

fn main() {
    let more = given("ONLY").is_none();
    let machine = |id, label, version, method| Machine {
        id,
        label,
        version,
        method,
        running: 0,
        providers: &[],
        fails: false,
        continues: false,
    };
    let own = server::start(Machine {
        running: 2,
        continues: true,
        ..machine("own", "Laptop", "0.3.0", None)
    });
    // SAFETY: only the stand-in runs yet, and it reads no variables before it is asked.
    unsafe {
        std::env::set_var("T3_URL", own);
        std::env::set_var("T3_TOKEN", "once");
    }
    OTHERS
        .set([
            (
                "Build server",
                server::start(Machine {
                    running: 1,
                    providers: if more { LATER } else { &[] },
                    fails: given("FAIL").is_some(),
                    ..machine(
                        "build",
                        "Build server",
                        if more { "0.2.0" } else { "0.3.0" },
                        Some("boot-service"),
                    )
                }),
            ),
            (
                "Studio",
                server::start(machine(
                    "studio",
                    "Studio",
                    if more { "0.2.0" } else { "0.3.0" },
                    Some("boot-service"),
                )),
            ),
            (
                "Mac mini",
                server::start(Machine {
                    providers: if more { &["codex"] } else { &[] },
                    ..machine("mini", "Mac mini in the living room", "0.2.0", None)
                }),
            ),
            ("Old laptop", "http://127.0.0.1:9".to_owned()),
        ])
        .ok();
    demo::run("Update everything", (number("WIDTH", 900.0), 640.0), setup, view);
}

static OTHERS: std::sync::OnceLock<[(&str, String); 4]> = std::sync::OnceLock::new();

/// Reaches a stand-in the way a paired server is reached.
struct Paired(&'static str, String);

impl Connector for Paired {
    fn open(&mut self, on_close: OnClose, _: &mut ConnectionEvents) -> Result<Link, Failure> {
        let connect = || {
            let session = Session::sign_in(&self.1, "once")?;
            let client = session.connect(on_close)?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((session, client))
        };
        let (session, client) =
            connect().map_err(|_| Failure::transient("The machine did not answer."))?;
        let environment = Environment {
            label: self.0.into(),
            http_base: session.http_base,
            access_token: session.access_token,
            client,
        };
        let id = self.0.to_lowercase().replace(' ', "-").into();
        Ok(Link { id, environment, build: String::new() })
    }
}

fn setup(app: &mut App) {
    let folder = given("HOME_DIR").map_or_else(
        || std::env::temp_dir().join(format!("update-everything-{}", std::process::id())),
        Into::into,
    );
    t3_store::register(app);
    t3_prefs::register_in(app, &folder);
    t3_ui::register(app);
    t3_backend::register(app);
    t3_server_updates::register_as(app, "0.3.0");
    t3_sidebar_chrome::register(app);
    t3_model_picker::register(app);
    t3_settings_general::register(app);
    t3_settings_appearance::register(app);
    t3_settings_connections::register(app);
    t3_settings_providers::register(app);
    t3_desktop::register(app);
    t3_update_everything::register(app);
    let handle = app.handle.clone().expect("the demo gives the app a handle");
    handle.update(|app: &mut App, tx: &mut Tx| {
        for (label, url) in OTHERS.get().expect("set in main") {
            let id = label.to_lowercase().replace(' ', "-");
            t3_backend::add_connector(app, tx, &id, label, Box::new(Paired(label, url.clone())));
        }
        let (status, percent) = match given("APP").as_deref() {
            Some("available") => (UpdateStatus::Available, 0),
            Some("ready") => (UpdateStatus::Ready, 100),
            Some("downloading") => (UpdateStatus::Downloading, 40),
            _ => return,
        };
        let version = given("VERSION").unwrap_or_else(|| "0.4.0".into());
        t3_desktop::pretend_update(app, tx, status, &version, percent);
        if let Some(path) = given("NOTES") {
            app.get_mut::<t3_desktop::Updates>().notes =
                Some(std::fs::read_to_string(path).unwrap());
        }
    });
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    let c = &app.colors;
    let sidebar = col()
        .w(number("SIDEBAR", 272.0))
        .h_full()
        .border_sides([0.0, 1.0, 0.0, 0.0], c.hairline)
        .child(el().grow(1.0))
        .child(t3_sidebar_chrome::footer(app, cx));
    let route = text(format!("{:?}", app.route)).font(font::ROW).color(c.text_muted);
    row().w_full().h_full().child(sidebar).child(el().padding(16.0).child(route))
}
