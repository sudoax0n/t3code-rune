//! Pull request detail, activity, checks, merge actions.
//!
//! [`panel`] shows one pull request by its address, on the pull requests page and in the right
//! panel. It loads when it appears and follows the server while it is open.

mod actions;
pub mod breakdown;
mod forge;
mod handoff;
mod link;
mod logic;
pub mod machines;
mod picks;
mod prompt;
mod state;
mod talk;
mod view;
mod wire;

use rune::{Cx, El, Tx};
use t3_core::{App, EnvironmentId};
use t3_pr_code::{ShowCode, ShowGuide};

use crate::state::{Key, Tab};
pub use view::{check_rows, layer_mark};
pub use wire::{Check, Layer, Stack};

/// The workflows page supplies this section to both pull request and issue details.
pub struct WorkflowRuns(pub fn(&App, serde_json::Value) -> Option<El>);
pub use link::{dialog as link_dialog, open as open_link_dialog};
pub use state::reveal;
pub use t3_pr_code::anchor::base as base_url;

/// Emitted on the pull requests page when another part of a stack is chosen there. Beside a
/// thread the right panel opens it instead.
pub struct ShowPullRequest {
    pub environment: EnvironmentId,
    pub url: String,
}

/// Call it after `t3_pr_code::register`, which learns here how to start a thread.
pub fn register(app: &mut App) {
    breakdown::register(app);
    state::register(app);
    app.insert(t3_markdown::PullRequestMenuItem(link::message_item));
    app.insert(t3_markdown::PullRequestInput(|app, environment, url| {
        let link = forge::parse(url)?;
        let project = forge::project_for(app, environment, &link)?;
        Some(serde_json::json!({
            "projectId": project, "host": link.host,
            "repository": link.repository, "number": link.number,
        }))
    }));
    app.on::<t3_core::intent::OpenPanel>(|app, tx, open| {
        if let t3_core::intent::Panel::PullRequest { environment, url } = &open.panel {
            reveal(app, tx, environment, url);
        }
    });
    app.insert_per_window::<link::Linking>();
    app.on::<ShowCode>(|app, tx, ShowCode { environment, url }| {
        state::show_tab(app, tx, &Key::new(environment, url), Tab::Code);
    });
    app.on::<ShowGuide>(|app, tx, ShowGuide { environment, url }| {
        state::show_tab(app, tx, &Key::new(environment, url), Tab::Guide);
    });
    app.on::<t3_core::intent::LinkPullRequest>(|app, tx, request| {
        let thread = &request.0;
        if app.route == t3_core::Route::Thread(thread.clone())
            && app.environments.contains_key(&thread.environment)
            && t3_prefs::server::capability(app, &thread.environment, "threadPullRequests")
            && app.get::<t3_store::Store>().thread(thread).is_some()
        {
            link::open(app, tx, thread);
        }
    });
    app.fill(t3_core::Slot::Overlay("link-pull-request"), |app, _| {
        link::dialog(app);
        rune::el().absolute(0.0, 0.0)
    });
    app.command("pullRequest.copyNumber", |app, tx| {
        if let Some(key) = state::front(app) {
            view::copy_number(app, tx, &key);
        }
    });
    t3_pr_code::on_hand_off(app, |app, tx, environment, url, task| {
        let key = Key::new(environment, url);
        handoff::start_task(app, tx, &key, task);
    });
}

/// The project on this server that can read a pull request link.
pub fn project_for_url(app: &App, environment: &EnvironmentId, url: &str) -> Option<String> {
    let link = forge::parse(url)?;
    forge::project_for(app, environment, &link)
}

/// Whether a project here can read the pull request behind a web link.
pub fn can_open(app: &App, environment: &EnvironmentId, url: &str) -> bool {
    // A URL with user info can put a different host before the first colon.
    let Some((_, rest)) = url.split_once("://") else { return false };
    let Some((authority, _)) = rest.split_once('/') else { return false };
    !authority.contains('@')
        && forge::parse(url)
            .is_some_and(|link| forge::project_for(app, environment, &link).is_some())
}

/// One pull request, filling its parent.
pub fn panel(app: &App, cx: &mut Cx<App>, environment: &EnvironmentId, url: &str) -> El {
    view::panel(app, cx, environment, url)
}

/// A pull request as the server would describe it, for scenes without one.
#[doc(hidden)]
pub fn seed(
    app: &mut App,
    environment: &EnvironmentId,
    url: &str,
    [detail, activity, stack, threads]: [serde_json::Value; 4],
) {
    state::seed(app, &Key::new(environment, url), detail, activity, stack, threads);
}

/// The first page of artifacts, with one of them open. Its HTML is what `list` says it is.
#[doc(hidden)]
pub fn seed_artifacts(
    app: &mut App,
    environment: &EnvironmentId,
    url: &str,
    list: serde_json::Value,
    open: Option<u64>,
) {
    state::seed_artifacts(app, &Key::new(environment, url), list, open);
}

/// What pressing the tab at `index` of Summary, Guide, Timeline, Code and Artifacts does.
#[doc(hidden)]
pub fn show(app: &mut App, tx: &mut Tx, environment: &EnvironmentId, url: &str, index: usize) {
    let tab = [Tab::Summary, Tab::Guide, Tab::Timeline, Tab::Code, Tab::Artifacts][index];
    state::show_tab(app, tx, &Key::new(environment, url), tab);
}
