//! What can be done to a pull request from its row.

use rune::Tx;
use serde_json::{Value, json};
use t3_core::intent::Navigate;
use t3_core::{App, EnvironmentId, Route, ThreadRef};
use t3_prefs::{now_ms, server, t, ui_state};
use t3_store::{
    InteractionMode, ModelSelection, NewThread, Project, RuntimeMode, Store, Workspace,
    create_thread, new_id,
};
use t3_ui::{Confirm, Icon, Toast, confirm, dismiss_toast, toast};

use crate::changes::{self, Action, Change};
use crate::load;
use crate::model::{Failure, Row, State, Summary};
use crate::state::{rebuild, state, state_mut};

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Close => "Close",
            Self::Merge => "Merge",
            Self::Ready => "Ready for review",
            Self::Reopen => "Reopen",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Close => Icon::GitPullRequestClosed,
            Self::Merge => Icon::GitMerge,
            Self::Ready => Icon::CircleCheck,
            Self::Reopen => Icon::RotateCcw,
        }
    }

    pub fn is_final(self) -> bool {
        self == Self::Close
    }

    fn done(self) -> &'static str {
        match self {
            Self::Close => "Pull request closed",
            Self::Merge => "Merge requested",
            Self::Ready => "Marked ready for review",
            Self::Reopen => "Pull request reopened",
        }
    }

    fn failed(self) -> (&'static str, &'static str) {
        match self {
            Self::Close => (
                "Could not close this pull request",
                "The host refused it. Check that you have write access, or that you opened it.",
            ),
            Self::Merge => (
                "Could not merge this pull request",
                "The host refused the merge. Check that you have write access, that the checks it requires have passed, and that the branch is not conflicting.",
            ),
            Self::Ready => (
                "Could not mark this ready for review",
                "The host refused it. Check that you have write access to this repository.",
            ),
            Self::Reopen => (
                "Could not reopen this pull request",
                "The host refused it. Check that you have write access, and that the branch still exists.",
            ),
        }
    }
}

/// The actions its menu offers now.
pub fn available(app: &App, row: &Row) -> Vec<Action> {
    let list = state(app);
    if list.working.contains(&row.key()) {
        return Vec::new();
    }
    let providers = list.overview().map(|merged| merged.providers.as_slice());
    changes::actions(row, providers.unwrap_or_default())
}

/// Merging cannot be undone, so it asks first. The rest runs at once.
pub fn start(app: &mut App, tx: &mut Tx, row: &Row, action: Action) {
    if action != Action::Merge {
        run(app, tx, row, action, json!({}));
        return;
    }
    let row = row.clone();
    let question = Confirm::new(t(app, "Merge pull request?", &[]))
        .body(format!("#{} {}", row.number, row.title))
        .action(t(app, "Merge", &[]))
        .cancel_label(t(app, "Cancel", &[]))
        .on_confirm(move |app, tx| merge(app, tx, &row));
    confirm(app, tx, question);
}

pub fn reference(row: &crate::model::Entry) -> Value {
    json!({ "projectId": row.project_id, "host": row.host, "repository": row.repository,
        "number": row.number })
}

fn with(mut payload: Value, more: &Value) -> Value {
    if let (Some(payload), Some(more)) = (payload.as_object_mut(), more.as_object()) {
        payload.extend(more.clone());
    }
    payload
}

fn names<'a>(value: &'a Value, at: &str) -> Vec<&'a str> {
    let list = value.pointer(at).and_then(Value::as_array);
    list.into_iter().flatten().filter_map(Value::as_str).collect()
}

/// How this can be merged right now, or why it cannot.
fn merge_method(
    detail: &Value,
    preferred: impl IntoIterator<Item = &'static str>,
) -> Result<String, &'static str> {
    let refused = "This pull request cannot be merged.";
    let field = |name: &str| detail.get(name).and_then(Value::as_str);
    let can = |at| names(detail, at).contains(&"merge");
    if !can("/capabilities/actions")
        || !can("/viewerPermissions/actions")
        || field("state") != Some(State::Open.wire())
        || detail["isDraft"] == true
        || field("mergeability") == Some("conflicting")
    {
        return Err(refused);
    }
    let allowed = |method: &&str| detail["mergeCapabilities"][*method] == true;
    let methods = names(detail, "/capabilities/mergeMethods").into_iter().filter(allowed);
    let methods: Vec<&str> = methods.collect();
    let method = preferred.into_iter().find(|method| methods.contains(method));
    method.or(methods.first().copied()).map(str::to_owned).ok_or(refused)
}

fn refuse(app: &mut App, tx: &mut Tx, row: &Row, action: Action, reason: Option<String>) {
    state_mut(app).working.remove(&row.key());
    let (title, hint) = action.failed();
    let reason = reason.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| t(app, hint, &[]));
    toast(app, tx, Toast::error(t(app, title, &[])).description(reason));
}

/// Reads the pull request first, because the row may be older than its last push.
fn merge(app: &mut App, tx: &mut Tx, row: &Row) {
    state_mut(app).working.insert(row.key());
    tx.animated();
    let payload = with(reference(row), &json!({ "allowStale": false }));
    let row = row.clone();
    app.call(&row.environment.clone(), "pullRequests.detail", payload, move |app, tx, answer| {
        let detail = match answer {
            Ok(detail) => detail,
            Err(error) => {
                let reason = Failure::read(&error).0.message;
                return refuse(app, tx, &row, Action::Merge, Some(reason));
            }
        };
        let settings = server::project_settings(app, &row.environment, &row.project_id);
        let preferred = ui_state::merge_methods(app, settings.pull_request_merge_method);
        let method = match merge_method(&detail, preferred) {
            Ok(method) => method,
            Err(reason) => {
                let reason = t(app, reason, &[]);
                return refuse(app, tx, &row, Action::Merge, Some(reason));
            }
        };
        let more = json!({ "mergeMethod": method, "expectedHeadSha": detail["headSha"] });
        if names(&detail, "/capabilities/stackActions").is_empty() {
            return run(app, tx, &row, Action::Merge, more);
        }
        let (from, payload) = (row.environment.clone(), reference(&row));
        app.call(&from, "pullRequests.stack", payload, move |app, tx, stack| match stack {
            Ok(Value::Null) => run(app, tx, &row, Action::Merge, more),
            Ok(_) => {
                let reason = t(app, "Open this pull request to merge its stack.", &[]);
                refuse(app, tx, &row, Action::Merge, Some(reason));
            }
            Err(error) => {
                let reason = Failure::read(&error).0.message;
                refuse(app, tx, &row, Action::Merge, Some(reason));
            }
        });
    });
}

fn run(app: &mut App, tx: &mut Tx, row: &Row, action: Action, more: Value) {
    let key = row.key();
    let list = state_mut(app);
    list.working.insert(key.clone());
    // A merge can be queued by its host, so it shows once the host has answered.
    if action != Action::Merge {
        list.changes.insert(key.clone(), Change::assumed(row, action, now_ms()));
    }
    rebuild(app);
    tx.animated();
    let asked = json!({ "action": action.wire(), "replyWithSummary": true });
    let payload = with(with(reference(row), &asked), &more);
    let row = row.clone();
    app.call(
        &row.environment.clone(),
        "pullRequests.runAction",
        payload,
        move |app, tx, answer| {
            let answer = match answer {
                Ok(answer) => answer,
                Err(error) => {
                    state_mut(app).changes.remove(&key);
                    rebuild(app);
                    return refuse(app, tx, &row, action, Some(Failure::read(&error).0.message));
                }
            };
            let list = state_mut(app);
            list.working.remove(&key);
            if let Ok(summary) = serde_json::from_value::<Summary>(answer) {
                list.changes.insert(key, Change::answered(&summary, now_ms()));
            }
            rebuild(app);
            toast(app, tx, Toast::success(t(app, action.done(), &[])));
            load::reread(app, tx, &row.environment);
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checkout {
    Worktree,
    Here,
}

fn converted(selection: &impl serde::Serialize) -> Option<ModelSelection> {
    serde_json::from_value(serde_json::to_value(selection).ok()?).ok()
}

/// The model a new thread of this project starts with.
fn model(app: &App, environment: &str, project: &Project) -> Option<ModelSelection> {
    if let Some(own) = &project.default_model_selection {
        return Some(own.clone());
    }
    let settings = server::project_settings(app, environment, &project.id);
    let set = settings.default_model_selection.or(settings.fallback_model_selection);
    if let Some(set) = set.as_ref().and_then(converted) {
        return Some(set);
    }
    let usable = server::providers(app, environment).iter().find(|p| p.enabled && p.installed);
    let provider = usable.filter(|provider| !provider.models.is_empty())?;
    let models = &provider.models;
    let model = models.iter().find(|model| model.is_default).or(models.first())?;
    Some(ModelSelection {
        instance_id: provider.instance_id.as_str().into(),
        model: model.slug.as_str().into(),
        ..ModelSelection::default()
    })
}

fn project(app: &App, environment: &str, id: &str) -> Option<std::sync::Arc<Project>> {
    app.get::<Store>().project(environment, id).cloned()
}

pub fn can_check_out(app: &App, row: &Row) -> bool {
    row.state != State::Merged
        && app.environments.contains_key(&row.environment)
        && project(app, &row.environment, &row.project_id).is_some()
}

/// Puts the pull request's branch in a worktree of its own, or in the project folder, and opens a
/// new thread there.
pub fn check_out(app: &mut App, tx: &mut Tx, row: &Row, how: Checkout) {
    let (from, project) = match &state(app).checkout {
        Some(target) => {
            let Some(copy) = target.project(app, &row.environment, &row.project_id) else {
                return toast(app, tx, Toast::error(t(app, "Not connected", &[])));
            };
            (target.environment.clone(), copy.clone())
        }
        None => {
            let Some(project) = project(app, &row.environment, &row.project_id) else { return };
            (row.environment.clone(), project)
        }
    };
    let key = format!("pull-request-checkout-{}", row.key());
    let waiting = t(app, "Preparing the pull request checkout...", &[]);
    toast(app, tx, Toast::loading(waiting).key(&key));
    // The server runs the project's setup script for this thread, so its id is settled now.
    let thread = new_id();
    let mode = if how == Checkout::Worktree { "worktree" } else { "local" };
    let payload = json!({ "cwd": project.workspace_root, "reference": row.url, "mode": mode,
        "threadId": thread });
    app.call(&from.clone(), "git.preparePullRequestThread", payload, move |app, tx, answer| {
        let failed = |app: &mut App, tx: &mut Tx, reason: String| {
            let title = t(app, "Could not prepare the pull request checkout", &[]);
            toast(app, tx, Toast::error(title).description(reason).key(&key));
        };
        let prepared = match answer {
            Ok(prepared) => prepared,
            Err(error) => return failed(app, tx, Failure::read(&error).0.message),
        };
        let text = |name: &str| prepared.get(name).and_then(Value::as_str).map(str::to_owned);
        let branch = text("branch");
        let workspace = match text("worktreePath") {
            Some(worktree_path) => Workspace::ExistingWorktree { worktree_path, branch },
            None => Workspace::Root { branch },
        };
        let Some(model_selection) = model(app, &from, &project) else {
            return failed(app, tx, t(app, "Choose a model for this project first.", &[]));
        };
        let runtime = server::project_settings(app, &from, &project.id).default_runtime_mode;
        let runtime = serde_json::to_value(runtime).ok();
        let new = NewThread {
            project: project.id.clone(),
            title: t(app, "New thread", &[]),
            model_selection,
            runtime_mode: runtime
                .and_then(|mode| serde_json::from_value::<RuntimeMode>(mode).ok())
                .unwrap_or_default(),
            interaction_mode: InteractionMode::default(),
            workspace,
            id: Some(thread),
            ..NewThread::default()
        };
        let on_head = prepared["isOnPullRequestHead"] != json!(false);
        let done = move |app: &mut App, tx: &mut Tx, result: Result<(), t3_core::RpcError>| {
            if let Err(error) = result {
                let title = t(app, "Could not open a thread", &[]);
                toast(app, tx, Toast::error(title).description(error.to_string()).key(&key));
                return;
            }
            let (title, body) = match how {
                _ if !on_head => (
                    "Checked out, but not confirmed on the latest commit",
                    "This checkout could not be confirmed at the pull request's latest commit, so its code may differ. Local commits or uncommitted work keep a checkout where it is.",
                ),
                Checkout::Here => (
                    "Checked out here",
                    "This repository is on the pull request's branch, with a thread open on it.",
                ),
                Checkout::Worktree => (
                    "Checked out",
                    "The pull request is in its own worktree, with a thread open on it.",
                ),
            };
            dismiss_toast(app, tx, &key);
            let title = t(app, title, &[]);
            let done = if on_head { Toast::success(title) } else { Toast::warning(title) };
            let body = t(app, body, &[]);
            toast(app, tx, done.description(body));
        };
        let thread = create_thread(app, tx, &from, new, done);
        open_thread(app, tx, thread);
    });
}

fn open_thread(app: &mut App, tx: &mut Tx, thread: ThreadRef) {
    app.emit(tx, Navigate(Route::Thread(thread)));
}

pub fn follow(app: &mut App, tx: &mut Tx, url: &str) -> bool {
    if app.route != Route::Page(crate::PAGE) {
        return false;
    }
    let Some(source) = state(app).tabs.active().cloned() else { return false };
    let environment = &source.environment;
    if !app.environments.contains_key(environment) {
        return false;
    }
    if t3_pr_detail::project_for_url(app, environment, url).is_some() {
        select(app, tx, environment, url);
        return true;
    }
    // GitHub writes #12 as an issue link even when it names a pull request.
    let Some((host, repository, number)) = t3_markdown::bare_issue(url) else { return false };
    if !source.url.split_once("://").is_some_and(|(_, rest)| {
        rest.split('/').next().is_some_and(|name| name.eq_ignore_ascii_case(host))
    }) {
        return false;
    }
    let pull = format!("https://{host}/{repository}/pull/{number}");
    let Some(project) = t3_pr_detail::project_for_url(app, environment, &pull) else {
        return false;
    };
    let which =
        json!({"projectId": project, "host": host, "repository": repository, "number": number});
    let original = url.to_owned();
    let list = state_mut(app);
    list.link_turn += 1;
    let turn = list.link_turn;
    app.call(&environment.clone(), "pullRequests.preview", which, move |app, tx, reply| {
        if app.route != Route::Page(crate::PAGE) || state(app).link_turn != turn {
            return;
        }
        let found = reply.ok();
        let url = found.as_ref().and_then(|it| it["url"].as_str()).unwrap_or(&original);
        if app.environments.contains_key(&source.environment)
            && t3_pr_detail::project_for_url(app, &source.environment, url).is_some()
        {
            select(app, tx, &source.environment, url);
        } else {
            t3_ui::open_link(app, tx, url);
        }
    });
    true
}

/// Shows the pull request beside the list.
pub fn select(app: &mut App, tx: &mut Tx, environment: &EnvironmentId, url: &str) {
    let url = t3_pr_detail::reveal(app, tx, environment, url);
    let selection =
        crate::state::Selection { environment: environment.clone(), url: url.to_owned() };
    let list = state_mut(app);
    list.link_turn += 1;
    list.tabs.show(selection);
    crate::tabs::reveal(app, tx);
}

pub fn close_detail(app: &mut App, tx: &mut Tx) {
    let list = state_mut(app);
    list.link_turn += 1;
    list.tabs.open = false;
    list.maximized = false;
    tx.focus_when_shown(crate::page::LIST, false);
    tx.animated();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_link_uses_the_selected_server_and_preserves_the_list() {
        let mut app = App::default();
        t3_store::register(&mut app);
        let server = t3_store::fixtures::fill(&mut app).long.environment;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            while socket.read().is_ok() {}
        });
        app.environments.insert(
            server.clone(),
            t3_core::Environment {
                label: "Remote".into(),
                http_base: String::new(),
                access_token: String::new(),
                client: t3_rpc::Client::connect(&url, |_| {}).unwrap(),
            },
        );
        t3_ui::register(&mut app);
        t3_markdown::register(&mut app);
        crate::register(&mut app);
        app.route = Route::Page(crate::PAGE);
        const SOURCE: &str = "https://github.com/acme/atlas/pull/412";
        const TARGET: &str = "https://github.com/acme/harbor/pull/409";
        select(&mut app, &mut Tx::default(), &server, SOURCE);
        state_mut(&mut app).sent = "avatars".into();
        let mut rt = rune::Runtime::new(
            app,
            |app, cx| {
                let page = t3_markdown::Page::new("github", SOURCE, "local");
                t3_markdown::preview(
                    app,
                    cx,
                    "description",
                    &format!("[Earlier fix]({TARGET})"),
                    None,
                    &page,
                    None,
                )
            },
            (500.0, 200.0),
            rune::Env::default(),
        );
        rt.frame(0.0);
        rt.click(TARGET);
        rt.frame(1.0);
        assert!(rt.take_url_requests().is_empty());
        let list = state(&rt.state);
        let selected = list.tabs.active().unwrap();
        assert_eq!(selected.environment, server);
        assert_eq!(selected.url, TARGET);
        assert_eq!(list.sent, "avatars");
        assert_eq!(
            t3_pr_detail::project_for_url(&rt.state, &server, TARGET).as_deref(),
            Some("harbor")
        );
        assert!(!follow(
            &mut rt.state,
            &mut Tx::default(),
            "https://gitlab.com/acme/harbor/-/merge_requests/409",
        ));
        select(&mut rt.state, &mut Tx::default(), &server, SOURCE);
        rt.state.environments.remove(&server);
        rt.click(TARGET);
        rt.frame(1.0);
        assert_eq!(rt.take_url_requests(), [TARGET]);
        assert_eq!(state(&rt.state).tabs.active().unwrap().url, SOURCE);
    }

    #[test]
    fn a_merge_uses_the_preferred_method_only_where_it_is_allowed() {
        let detail = json!({
            "state": "open", "isDraft": false, "mergeability": "mergeable",
            "capabilities": { "actions": ["merge"], "mergeMethods": ["merge", "squash", "rebase"] },
            "viewerPermissions": { "actions": ["merge"] },
            "mergeCapabilities": { "merge": false, "squash": true, "rebase": true },
        });
        assert_eq!(merge_method(&detail, ["merge", "rebase"]).as_deref(), Ok("rebase"));
        assert_eq!(merge_method(&detail, ["merge"]).as_deref(), Ok("squash"));
        let mut missing = detail.clone();
        missing["capabilities"]["mergeMethods"] = json!(["fast-forward", "squash"]);
        assert_eq!(merge_method(&missing, ["fast-forward"]).as_deref(), Ok("squash"));
        missing["mergeCapabilities"] = Value::Null;
        assert!(merge_method(&missing, ["squash"]).is_err());
        let draft = with(detail.clone(), &json!({ "isDraft": true }));
        assert!(merge_method(&draft, []).is_err());
        let refused = with(detail, &json!({ "viewerPermissions": { "actions": [] } }));
        assert!(merge_method(&refused, []).is_err());
    }
}
