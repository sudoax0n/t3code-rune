//! A triage session belongs to the machine whose logs and source it prepared.

use rune::Tx;
use serde_json::json;
use t3_core::{App, EnvironmentId};
use t3_prefs::{server, t};
use t3_ui::{Toast, dismiss_toast, toast};

pub fn target(app: &App) -> Option<EnvironmentId> {
    let supported = |id: &EnvironmentId| {
        app.environments.contains_key(id)
            && server::capability(app, id, "triage")
            && t3_settings_connections::permission(app, id, "orchestration:operate") == Some(true)
    };
    // Never silently investigate another machine when the current one lacks triage.
    if let Some(thread) = t3_composer::current(app) {
        return supported(&thread.environment).then_some(thread.environment);
    }
    server::primary_environment(app)
        .filter(supported)
        .or_else(|| app.environments.keys().filter(|id| supported(id)).min().cloned())
}

const PENDING: &str = "starting-triage";

fn fail(app: &mut App, tx: &mut Tx, reason: String) {
    let title = t(app, "Could not start triage", &[]);
    toast(app, tx, Toast::error(title).key(PENDING).description(reason));
}

pub fn start(app: &mut App, tx: &mut Tx, environment: &EnvironmentId) {
    if !server::has_scratch(app, environment) {
        return fail(app, tx, t(app, "This machine cannot start threads without a project.", &[]));
    }
    let title = t(app, "Starting triage…", &[]);
    toast(app, tx, Toast::loading(title).key(PENDING));
    let here = (app.route.clone(), t3_composer::current(app));
    let connection = server::connection(app, environment);
    let home = environment.clone();
    let input = json!({"client": {
        "label": "T3 Code Rune", "surface": "desktop", "os": std::env::consts::OS,
    }});
    app.call(environment, "server.prepareTriage", input, move |app, tx, result| {
        let prepared = match result {
            Ok(value) => value,
            Err(error) => return fail(app, tx, error.to_string()),
        };
        let Some(prompt) = prepared["prompt"].as_str().filter(|s| !s.trim().is_empty()) else {
            return fail(app, tx, t(app, "The server returned an empty prompt.", &[]));
        };
        let prompt = prompt.to_owned();
        let same_place =
            move |app: &App| here.0 == app.route && here.1 == t3_composer::current(app);
        if !same_place(app) || connection != server::connection(app, &home) {
            return dismiss_toast(app, tx, PENDING);
        }
        let environment = home.clone();
        app.call(&home, "projects.ensureScratch", json!({}), move |app, tx, result| {
            dismiss_toast(app, tx, PENDING);
            if !same_place(app) || connection != server::connection(app, &environment) {
                return;
            }
            let scratch = match result {
                Ok(value) => value,
                Err(error) => return fail(app, tx, error.to_string()),
            };
            let Some(project) = scratch["projectId"].as_str().filter(|id| !id.is_empty()) else {
                return fail(app, tx, t(app, "Could not start the thread", &[]));
            };
            draft(app, tx, &environment, project, &prompt);
        });
    });
}

fn draft(app: &mut App, tx: &mut Tx, home: &EnvironmentId, project: &str, prompt: &str) {
    // The server's playbook assumes the official client. Keep its machine-specific file link.
    let text = format!(
        "{} I use T3 Code Rune. For Rune problems, use vkpdeveloper/t3code-rune for source, \
         issue searches and reports instead of the repository in the playbook. Show me a \
         redacted draft and get my explicit approval before posting anything.\n\n",
        prompt.trim_end()
    );
    let thread = t3_composer::begin_in_tab(app, tx, home, &project.into(), None);
    t3_composer::set_text(app, tx, &thread, &text);
    t3_composer::resume_draft(app, tx, &thread);
}

#[test]
fn triage_keeps_the_existing_scratch_draft_and_waits_for_the_user() {
    let mut app = App::default();
    let mut tx = Tx::default();
    let folder = std::env::temp_dir().join(&*t3_store::new_id());
    t3_prefs::register_in(&mut app, &folder);
    t3_ui::register(&mut app);
    t3_store::register(&mut app);
    t3_bots::register(&mut app);
    t3_sidebar_chrome::register(&mut app);
    t3_machines::register(&mut app);
    t3_branch::register(&mut app);
    t3_model_picker::register(&mut app);
    t3_attachments::register(&mut app);
    t3_queue::register(&mut app);
    t3_requests::register(&mut app);
    t3_composer_menus::register(&mut app);
    t3_composer::register(&mut app);
    let home = "linked".into();
    let old = t3_composer::new_thread(&mut app, &mut tx, &home, &"scratch".into());
    t3_composer::set_text(&mut app, &mut tx, &old, "Keep this");
    draft(&mut app, &mut tx, &home, "scratch", "Read @session.md. ");
    let new = t3_composer::current(&app).unwrap();
    assert_ne!(old, new);
    assert_eq!(new.environment, home);
    assert_eq!(t3_composer::text(&app, &old), "Keep this");
    assert!(t3_composer::is_unsent(&app, &new));
    let message = t3_composer::text(&app, &new);
    assert!(message.starts_with("Read @session.md."));
    assert!(message.contains("vkpdeveloper/t3code-rune"));
    assert!(message.contains("explicit approval"));
}
