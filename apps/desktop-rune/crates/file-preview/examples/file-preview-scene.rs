//! One file of a real folder on a throwaway server:
//! `FOLDER=/path FILE=src/main.rs [LINE=20] [SIZE=720x800] scripts/test-server.sh
//! cargo run -p t3-file-preview --example file-preview-scene -- --realtime --at 3 --snap out.png`.
//! With `ATTACH=<type>` the file is uploaded, as one on a message is, and shown from there.

use rune::{Cx, El, Tx, col, el};
use serde_json::json;
use t3_core::{App, Environment, EnvironmentId, Route, ThreadRef, intent, session::Session};
use t3_rpc::Client;
use t3_settings_appearance::library::Mode;
use t3_store::{
    ModelSelection, NewProject, NewThread, Store, create_project, create_thread, new_id,
};

struct Live(ThreadRef);

/// The file on show, which links and folder menus change.
struct Shown(String);

struct Attached(Option<intent::AttachedFile>);

fn main() {
    let size = std::env::var("SIZE").ok().and_then(|size| {
        let (width, height) = size.split_once('x')?;
        Some((width.parse().ok()?, height.parse().ok()?))
    });
    t3_core::demo::run("File", size.unwrap_or((720.0, 800.0)), setup, view);
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

fn setup(app: &mut App) {
    t3_ui::register(app);
    let prefs = std::env::temp_dir().join(format!("file-scene-{}", std::process::id()));
    t3_prefs::register_in(app, &prefs);
    if let Ok(on) = std::env::var("RENDER") {
        t3_prefs::ui_state::set(app, "t3code.renderMarkdown", &(on == "1"));
    }
    t3_store::register(app);
    t3_markdown::register(app);
    t3_documents::register(app);
    t3_files::register(app);
    t3_branch::register(app);
    t3_composer_menus::register(app);
    t3_model_picker::register(app);
    t3_attachments::register(app);
    t3_queue::register(app);
    t3_requests::register(app);
    t3_composer::register(app);
    t3_file_preview::register(app);
    t3_settings_appearance::register(app);
    let light = std::env::var("THEME").is_ok_and(|theme| theme == "light");
    let mode = if light { Mode::Light } else { Mode::Dark };
    t3_settings_appearance::library::set_mode(app, &mut Tx::default(), mode);
    app.on::<intent::AddContext>(|_, _, context| {
        println!("context: {}\n{}", context.label, context.body);
    });
    app.on::<t3_files::PreviewFile>(|app, _, file| app.get_mut::<Shown>().0 = file.path.clone());
    app.on::<intent::OpenPanel>(|app, _, open| {
        println!("open: {:?}", open.panel);
        if let intent::Panel::File { path, .. } = &open.panel {
            app.get_mut::<Shown>().0 = path.clone();
        }
    });
    let session = Session::sign_in(&var("T3_URL"), &var("T3_TOKEN")).expect("signs in");
    let client = session.connect(|why| println!("closed: {why}")).expect("connects");
    let attached = std::env::var("ATTACH").ok().map(|mime| upload(&session, &client, mime));
    app.insert(Attached(attached));
    app.on::<intent::AttachFiles>(|_, _, attach| println!("attach: {:?}", attach.paths));
    let home = EnvironmentId::from("local");
    let environment = Environment {
        label: "Test".into(),
        http_base: var("T3_URL"),
        access_token: session.access_token.clone(),
        client,
    };
    app.environments.insert(home.clone(), environment);
    let thread = ThreadRef { environment: home, thread: new_id() };
    app.route = Route::Thread(thread.clone());
    app.insert(Live(thread));
    app.insert(Shown(var("FILE")));
}

fn upload(session: &Session, client: &Client, mime_type: String) -> intent::AttachedFile {
    let path = std::path::Path::new(&var("FOLDER")).join(var("FILE"));
    let bytes = std::fs::read(&path).expect("reads the file");
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let kind = if mime_type.starts_with("image/") { "image" } else { "file" };
    let file =
        json!({ "type": kind, "name": name, "mimeType": mime_type, "sizeBytes": bytes.len() });
    let (tx, rx) = std::sync::mpsc::channel();
    client.call("attachments.createUploadUrl", file, move |reply| drop(tx.send(reply)));
    let place = rx.recv().expect("answers").expect("takes the file");
    let to = format!("{}{}", session.http_base, place["relativeUrl"].as_str().expect("an address"));
    ureq::post(to).header("content-type", &mime_type).send(&bytes).expect("uploads");
    let id = place["attachmentId"].as_str().expect("an id").into();
    intent::AttachedFile { id, name, mime_type, size: bytes.len() as u64 }
}

fn begin(app: &mut App, tx: &mut Tx) {
    let thread = app.get::<Live>().0.clone();
    app.emit(tx, intent::Connected(thread.environment.clone()));
    let new =
        NewProject { title: "Demo".into(), workspace_root: var("FOLDER"), ..NewProject::default() };
    create_project(app, tx, &thread.environment.clone(), new, |_, _, result| {
        // A second run on the same server finds the project already there.
        if let Err(error) = result {
            println!("project: {error}");
        }
    });
}

fn add_thread(app: &mut App, tx: &mut Tx) {
    let thread = app.get::<Live>().0.clone();
    let project = app.get::<Store>().projects().next().map(|(_, project)| project.id.clone());
    let new = NewThread {
        project: project.expect("the project is there"),
        title: "Live".into(),
        model_selection: ModelSelection {
            instance_id: "codex".into(),
            model: "gpt-5".into(),
            ..ModelSelection::default()
        },
        id: Some(thread.thread.clone()),
        ..NewThread::default()
    };
    create_thread(app, tx, &thread.environment, new, |_, _, result| {
        result.expect("creates the thread");
    });
}

fn open(app: &mut App, tx: &mut Tx) {
    if let Some(line) = std::env::var("LINE").ok().and_then(|line| line.parse().ok()) {
        let thread = app.get::<Live>().0.clone();
        t3_file_preview::reveal(app, tx, &thread, &var("FILE"), line);
    }
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    let thread = &app.get::<Live>().0;
    let store = app.get::<Store>();
    let page = col().key("page").w_full().h_full().on_mount(begin);
    if let Some(file) = &app.get::<Attached>().0 {
        return page.child(t3_file_preview::attachment(app, cx, thread, file.clone()));
    }
    if store.thread(thread).is_some() {
        let file = t3_file_preview::panel(app, cx, thread, &app.get::<Shown>().0);
        return page.child(col().key("file").w_full().h_full().on_mount(open).child(file));
    }
    let has_project = store.projects().next().is_some();
    page.children(has_project.then(|| el().key("project").on_mount(add_thread)))
}
