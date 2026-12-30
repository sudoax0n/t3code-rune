//! The browser panel alone, on the server `scripts/test-server.sh` starts (run with `--realtime`).
//! `OPEN` is the address to open. With `AS=agent` an agent opens it, over the chat. With `AS=mac` it
//! opens in the app as on a Mac, and then in the browser agents work in. Without a server it shows
//! a thread of the fixtures. AS=remote exercises moving between the two on the same test server.

use rune::{Cx, El};
use t3_core::{App, Environment, EnvironmentId, Route, ThreadRef, demo, intent};
use t3_store::*;

fn main() {
    demo::run("Browser", (760.0, 640.0), setup, view);
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    match &app.route {
        Route::Thread(thread) if as_agent() => {
            rune::el().w_full().h_full().child(t3_preview::floating(app, cx, thread))
        }
        Route::Thread(thread) => t3_preview::panel(app, cx, thread),
        _ => rune::el(),
    }
}

fn as_agent() -> bool {
    std::env::var("AS").is_ok_and(|who| who == "agent")
}

fn setup(app: &mut App) {
    let folder = std::env::temp_dir().join(format!("browser-scene-{}", std::process::id()));
    t3_store::register(app);
    t3_prefs::register_in(app, &folder.join("prefs"));
    t3_ui::register(app);
    t3_preview::register(app);
    if std::env::var("THEME").is_ok_and(|theme| theme == "light") {
        t3_settings_appearance::register(app);
        let light = t3_settings_appearance::library::Mode::Light;
        t3_settings_appearance::library::set_mode(app, &mut rune::Tx::default(), light);
    }
    app.on_key = Some(t3_prefs::keys::on_key);
    app.on::<t3_preview::Revealed>(|app, tx, page| {
        eprintln!("asked to be seen: {} force={}", page.tab, page.force);
        t3_preview::float(app, tx, &page.thread, &page.thread, &page.tab);
    });
    app.on::<intent::AttachFiles>(|_, _, it| eprintln!("attach {:?}", it.paths));
    app.on::<intent::AddContext>(|_, _, it| eprintln!("context [{}]\n{}", it.label, it.body));
    if let (Ok(url), Ok(token)) = (std::env::var("T3_URL"), std::env::var("T3_TOKEN")) {
        return live(app, url, &token, &folder);
    }
    app.route = Route::Thread(fixtures::fill(app).long);
}

fn live(app: &mut App, url: String, token: &str, folder: &std::path::Path) {
    let remote = std::env::var("AS").is_ok_and(|who| who == "remote");
    let home = EnvironmentId::from(if remote { "remote" } else { "local" });
    let session = t3_core::session::Session::sign_in(&url, token).expect("signs in");
    let client = session.connect(|_| {}).expect("connects");
    let access_token = session.access_token.clone();
    let environment = Environment { label: "Test".into(), http_base: url, access_token, client };
    app.environments.insert(home.clone(), environment);
    let root = folder.join("project");
    std::fs::create_dir_all(&root).expect("a temp folder");
    let handle = app.handle.clone().expect("a running app");
    handle.update(move |app: &mut App, tx| {
        app.emit(tx, intent::Connected(home.clone()));
        let new = NewProject {
            title: "Atlas".into(),
            workspace_root: root.display().to_string(),
            ..NewProject::default()
        };
        let project = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (made, environment) = (project.clone(), home.clone());
        let id = create_project(app, tx, &home, new, move |app, tx, result| {
            result.expect("a project");
            let Some(project) = made.borrow_mut().take() else { return };
            let thread = ThreadRef { environment: environment.clone(), thread: new_id() };
            let new = NewThread {
                project,
                title: "Check the shop".into(),
                model_selection: ModelSelection {
                    instance_id: "codex".into(),
                    model: "gpt-5".into(),
                    ..ModelSelection::default()
                },
                id: Some(thread.thread.clone()),
                ..NewThread::default()
            };
            create_thread(app, tx, &environment, new, move |app, tx, result| {
                result.expect("a thread");
                app.route = Route::Thread(thread.clone());
                let Ok(url) = std::env::var("OPEN") else { return };
                if as_agent() {
                    let input = serde_json::json!({
                        "threadId": thread.thread, "runtime": "server", "url": url, "reveal": true,
                    });
                    app.call(&thread.environment, "preview.open", input, |_, _, reply| {
                        reply.expect("the server opens it");
                    });
                } else {
                    let is_mac = std::env::var("AS").is_ok_and(|who| who == "mac");
                    if is_mac || remote {
                        #[cfg(not(any(target_os = "macos", windows)))]
                        t3_web_view::pretend();
                        t3_preview::scene::own(app, thread.environment.clone());
                        t3_ui::after(app, std::time::Duration::from_secs(6), |app, tx| {
                            t3_preview::scene::open_for_agents(app, tx);
                        });
                    }
                    t3_preview::open_url(app, tx, &thread, &url);
                }
            });
        });
        *project.borrow_mut() = Some(id);
    });
}
