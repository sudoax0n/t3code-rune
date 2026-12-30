//! Issues page, detail and create.

mod activity;
mod candidates;
mod composer;
mod create;
mod detail;
mod detail_state;
mod filter_menu;
mod filters;
mod links;
mod list;
mod model;
mod page;
mod parts;
mod picker;
mod row;
mod saved_views;
mod state;
mod threads;
mod words;

use rune::{Cx, El, Tx};
use t3_core::intent::Panel;
use t3_core::{App, EnvironmentId, Route, Slot};
use t3_pr_detail::ShowPullRequest;
use t3_prefs::server::ServerConfigChanged;
use t3_store::ShellChanged;

pub use model::IssueRef;
use state::Again;

/// An issue was changed here, so what other pages hold of it is out of date.
pub struct IssueChanged {
    pub environment: EnvironmentId,
    pub url: String,
}

pub fn register(app: &mut App) {
    state::restore(app);
    app.insert(t3_markdown::IssueInput(|app, environment, url| {
        if !t3_prefs::server::capability(app, environment, "issues") {
            return None;
        }
        let reference = detail_state::reference(app, &(environment.clone(), url.into()))?;
        Some(serde_json::json!(reference))
    }));
    t3_images::register(app);
    app.fill(Slot::Page("issues"), page::view);
    t3_ui::keep_fresh(app, Route::Page("issues"), state::refresh_quietly);
    // What can be listed, and which projects are hidden, follows the servers.
    app.on(|app, tx, _: &ServerConfigChanged| state::reload(app, tx, Again::No));
    app.on(|app, tx, _: &ShellChanged| state::reload(app, tx, Again::No));
    app.on::<ShowPullRequest>(|app, tx, show| {
        if app.route == Route::Page("issues") {
            state::issues_mut(app).pull_request =
                Some((show.environment.clone(), show.url.clone()));
            tx.animated();
        }
    });
}

/// The issue beside a thread, in the thread's side panel.
pub fn panel(app: &App, cx: &mut Cx<App>, environment: &EnvironmentId, url: &str) -> El {
    let key = (environment.clone(), url.to_owned());
    detail::view(app, cx, &key, detail::thread_beside(app))
}

/// Says how to ask for an issue, for a page that knows it without the issue list. Goes before its
/// [`panel`] is drawn.
pub fn introduce(app: &mut App, environment: &EnvironmentId, url: &str, reference: IssueRef) {
    let key = (environment.clone(), url.to_owned());
    detail_state::held_mut(app, &key).reference = Some(reference);
}

/// Reads an issue again after it was changed elsewhere.
pub fn refresh(app: &mut App, tx: &mut Tx, environment: &EnvironmentId, url: &str) {
    detail_state::read(app, tx, &(environment.clone(), url.to_owned()), true);
}

/// A pull request opened from the issue takes the issue's place.
pub fn selected_panel(app: &App) -> Option<Panel> {
    let issues = app.try_get::<state::Issues>()?;
    let (environment, url) = issues.selected.clone()?;
    match issues.pull_request.clone() {
        Some((environment, url)) => Some(Panel::PullRequest { environment, url }),
        None => Some(Panel::Issue { environment, url }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_detail_opened_from_an_issue() {
        let mut app = App::default();
        app.insert(state::Issues::default());
        assert!(selected_panel(&app).is_none());
        state::issues_mut(&mut app).selected = Some(("local".into(), "issue".into()));
        assert!(matches!(selected_panel(&app), Some(Panel::Issue { url, .. }) if url == "issue"));
        state::issues_mut(&mut app).pull_request = Some(("remote".into(), "pr".into()));
        assert!(
            matches!(selected_panel(&app), Some(Panel::PullRequest { url, .. }) if url == "pr")
        );
    }
}
