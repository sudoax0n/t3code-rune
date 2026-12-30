//! Everything the panel changes on the host. The server decides what is allowed; a refusal says why.

use std::rc::Rc;
use std::time::Duration;

use rune::{TextEdit, Tx};
use serde_json::{Value, json};
use t3_core::{App, RpcError};
use t3_prefs::{server, t, ui_state};
use t3_ui::{Toast, toast};

use crate::logic;
use crate::state::{self, Failure, Key, merged, pr, pr_mut};
use crate::wire::*;

/// Runs on the second press; the first asks for it, and is forgotten after a moment.
pub fn press_twice(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    id: &str,
    run: impl FnOnce(&mut App, &mut Tx),
) {
    let Some(pr) = pr_mut(app, key) else { return };
    tx.animated();
    if pr.is_armed(id) {
        pr.armed = None;
        return run(app, tx);
    }
    let turn = pr.turn();
    pr.armed = Some((id.to_owned(), turn));
    let key = key.clone();
    t3_ui::after(app, Duration::from_secs(3), move |app, tx| {
        let Some(pr) = pr_mut(app, &key) else { return };
        if pr.armed.as_ref().is_some_and(|(_, armed)| *armed == turn) {
            pr.armed = None;
            tx.animated();
        }
    });
}

/// The method a merge uses: the one chosen here, the project's, the one used last, or the first.
pub fn merge_method(app: &App, key: &Key) -> Option<MergeMethod> {
    let pr = pr(app, key)?;
    let detail = pr.detail.get()?;
    let allowed = logic::merge_methods(detail);
    let project = server::project_settings(app, &key.environment, &detail.project_id);
    let preferred = ui_state::merge_methods(app, project.pull_request_merge_method);
    pr.method
        .into_iter()
        .map(MergeMethod::as_str)
        .chain(preferred)
        .find_map(|name| allowed.iter().copied().find(|method| method.as_str() == name))
        .or_else(|| allowed.first().copied())
}

pub fn choose_method(app: &mut App, tx: &mut Tx, key: &Key, method: MergeMethod) {
    ui_state::set(app, ui_state::PULL_REQUEST_MERGE_METHOD, &method);
    if let Some(pr) = pr_mut(app, key) {
        pr.method = Some(method);
        pr.armed = None;
    }
    tx.animated();
}

pub fn run(app: &mut App, tx: &mut Tx, key: &Key, action: Action) {
    run_with(app, tx, key, action, json!({}), Failed::plain(action));
}

pub fn comment_and_run(app: &mut App, tx: &mut Tx, key: &Key, action: Action) {
    let Some(panel) = pr(app, key) else { return };
    if panel.is_busy(action.as_str()) || !panel.detail.get().is_some_and(|d| logic::can(d, action))
    {
        return;
    }
    let target = key.clone();
    let started =
        t3_pr_code::post_comment(app, &key.environment, &key.url, move |app, tx, posted| {
            if let Some(panel) = pr_mut(app, &target) {
                panel.busy.remove(action.as_str());
            }
            if posted {
                let mut failed = Failed::plain(action);
                failed.title = match action {
                    Action::Close => "Comment posted, but could not close this pull request",
                    _ => "Comment posted, but could not reopen this pull request",
                };
                state::load_activity(app, tx, &target);
                run_with(app, tx, &target, action, json!({}), failed);
            }
        });
    if started && let Some(panel) = pr_mut(app, key) {
        panel.busy.insert(action.as_str().to_owned(), false);
        tx.animated();
    }
}

pub fn update_branch(app: &mut App, tx: &mut Tx, key: &Key, method: UpdateMethod) {
    let mut failed = Failed::plain(Action::UpdateBranch);
    if method == UpdateMethod::Rebase {
        failed.hint = "The host refused it. A rebase stops at the first commit that does not apply cleanly; updating with a merge commit may still work.";
    }
    // The new head is the person's own doing, so the panel follows it.
    let extra = json!({ "updateMethod": method });
    if let Some(pr) = pr_mut(app, key) {
        pr.head = None;
    }
    run_with(app, tx, key, Action::UpdateBranch, extra, failed);
}

/// What to say when the host refuses.
#[derive(Clone, Copy)]
struct Failed {
    title: &'static str,
    hint: &'static str,
}

impl Failed {
    fn plain(action: Action) -> Self {
        let (title, hint) = match action {
            Action::Merge => (
                "Could not merge this pull request",
                "The host refused the merge. Check that you have write access, that the checks it requires have passed, and that the branch is not conflicting.",
            ),
            Action::Ready => (
                "Could not mark this ready for review",
                "The host refused it. Check that you have write access to this repository.",
            ),
            Action::Draft => (
                "Could not convert this to a draft",
                "The host refused it. Check that you have write access to this repository.",
            ),
            Action::Close => (
                "Could not close this pull request",
                "The host refused it. Check that you have write access, or that you opened it.",
            ),
            Action::Reopen => (
                "Could not reopen this pull request",
                "The host refused it. Check that you have write access, and that the branch still exists.",
            ),
            Action::UpdateBranch => (
                "Could not update this branch",
                "The host refused it. Check that you have write access to the branch (a fork branch also needs its author to allow edits from maintainers), and that it does not conflict with the base.",
            ),
            Action::EnableAutoMerge => (
                "Could not turn on auto-merge",
                "The host refused it. Check that this repository allows auto-merge, that you have write access, and that there is something left for it to wait on.",
            ),
            Action::DisableAutoMerge => (
                "Could not turn off auto-merge",
                "The host refused it. Check that you have write access, and that the merge has not already happened.",
            ),
            Action::Revert => (
                "Could not open a revert pull request",
                "The host refused it. Check that you have write access, and that this pull request was merged on the host.",
            ),
            Action::DeleteBranch => (
                "Could not delete this branch",
                "The host refused it. Check that you have write access to the source repository and that the branch has not moved since this page loaded.",
            ),
            Action::ApproveWorkflows => (
                "Could not approve workflows",
                "The host refused it. Check that you have Actions write access and that these workflow runs are still awaiting approval.",
            ),
            Action::Unknown => ("Something went wrong. Try again.", ""),
        };
        Self { title, hint }
    }
}

pub fn say_failed(app: &mut App, tx: &mut Tx, title: &str, hint: &str, error: &RpcError) {
    let said = Failure::from(error).text;
    let text = if said.is_empty() { t(app, hint, &[]) } else { said };
    let title = t(app, title, &[]);
    let mut toasted = Toast::error(title);
    if !text.is_empty() {
        toasted = toasted.description(text);
    }
    toast(app, tx, toasted);
}

fn run_with(app: &mut App, tx: &mut Tx, key: &Key, action: Action, extra: Value, failed: Failed) {
    let method = merge_method(app, key);
    let Some(pr) = pr_mut(app, key).filter(|pr| !pr.is_busy(action.as_str())) else { return };
    let mut payload = merged(pr.reference(), json!({ "action": action }));
    let pins_head = matches!(action, Action::Merge | Action::EnableAutoMerge);
    if pins_head {
        let shown = pr.detail.get().and_then(|detail| detail.head_sha.clone());
        payload["mergeMethod"] = json!(method);
        if let Some(head) = pr.head.clone().or(shown) {
            payload["expectedHeadSha"] = json!(head);
        }
    }
    let payload = merged(payload, extra);
    pr.busy.insert(action.as_str().to_owned(), false);
    tx.animated();
    send(
        app,
        tx,
        key,
        "pullRequests.runAction",
        payload,
        move |app, tx, key, result| match result {
            Ok(_) => {
                if let Some(pr) = pr_mut(app, key) {
                    pr.busy.insert(action.as_str().to_owned(), true);
                }
                let done = match action {
                    Action::Revert => Some("Revert pull request opened"),
                    Action::DeleteBranch => Some("Branch deleted"),
                    _ => None,
                };
                if let Some(done) = done {
                    let title = t(app, done, &[]);
                    toast(app, tx, Toast::success(title));
                }
                state::refresh(app, tx, key);
            }
            Err(error) => {
                if let Some(pr) = pr_mut(app, key) {
                    pr.busy.remove(action.as_str());
                }
                say_failed(app, tx, failed.title, failed.hint, &error);
                // The refusal may mean that what is on screen is out of date.
                if pins_head {
                    state::load_detail(app, tx, key);
                }
            }
        },
    );
}

pub fn send(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    method: &str,
    payload: Value,
    done: impl FnOnce(&mut App, &mut Tx, &Key, Result<Value, RpcError>) + Send + 'static,
) {
    // A server that is gone never answers, and the button would wait for it.
    if !app.environments.contains_key(&key.environment) {
        let gone = RpcError::Disconnected(t(app, "Not connected", &[]));
        return done(app, tx, key, Err(gone));
    }
    let to = key.clone();
    app.call(&key.environment, method, payload, move |app, tx, result| {
        done(app, tx, &to, result);
        tx.animated();
    });
}

/// Marks `what` busy, calls, and clears the mark with the answer.
pub fn change(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    what: String,
    method: &str,
    extra: Value,
    done: impl FnOnce(&mut App, &mut Tx, &Key, Result<Value, RpcError>) + Send + 'static,
) {
    let Some(pr) = pr_mut(app, key).filter(|pr| !pr.is_busy(&what)) else { return };
    let payload = merged(pr.reference(), extra);
    pr.busy.insert(what.clone(), false);
    tx.animated();
    send(app, tx, key, method, payload, move |app, tx, key, result| {
        if let Some(pr) = pr_mut(app, key) {
            pr.busy.remove(&what);
        }
        done(app, tx, key, result);
    });
}

pub fn edit_detail(app: &mut App, key: &Key, edit: impl FnOnce(&mut Detail)) {
    if let Some(detail) = pr_mut(app, key).and_then(|pr| pr.detail.value.as_mut()) {
        edit(Rc::make_mut(detail));
    }
}

fn edit_activity(app: &mut App, key: &Key, edit: impl FnOnce(&mut Activity)) {
    if let Some(activity) = pr_mut(app, key).and_then(|pr| pr.activity.value.as_mut()) {
        edit(Rc::make_mut(activity));
    }
}

/// The same comment can sit in the list and in a thread.
fn edit_comment(app: &mut App, key: &Key, id: &str, edit: impl Fn(&mut Comment)) {
    edit_activity(app, key, |activity| {
        let threads = activity.review_threads.iter_mut().chain(&mut activity.overview_threads);
        let comments = threads.flat_map(|thread| &mut thread.comments);
        activity.comments.iter_mut().chain(comments).filter(|it| it.id == id).for_each(edit);
    });
}

pub const TITLE: &str = "title";
pub const BODY: &str = "body";

pub fn edit_title(app: &mut App, tx: &mut Tx, key: &Key) {
    let Some(pr) = pr_mut(app, key) else { return };
    pr.title = pr.detail.get().map(|detail| TextEdit::new(detail.title.clone()));
    tx.animated();
}

pub fn save_title(app: &mut App, tx: &mut Tx, key: &Key) {
    let Some(pr) = pr_mut(app, key) else { return };
    let Some(title) = pr.title.as_ref().map(|edit| edit.text.trim().to_owned()) else { return };
    let same = pr.detail.get().is_some_and(|detail| detail.title == title);
    if title.is_empty() || same {
        if same {
            pr.title = None;
        }
        tx.animated();
        return;
    }
    let extra = json!({ "title": title });
    change(app, tx, key, TITLE.into(), "pullRequests.update", extra, |app, tx, key, result| {
        match result {
            Ok(_) => {
                edit_detail(app, key, |detail| detail.title = title);
                if let Some(pr) = pr_mut(app, key) {
                    pr.title = None;
                }
            }
            Err(error) => {
                let hint = "The host refused the new title.";
                say_failed(app, tx, "The title could not be saved", hint, &error);
            }
        }
    });
}

pub fn edit_body(app: &mut App, tx: &mut Tx, key: &Key) {
    let Some(pr) = pr_mut(app, key) else { return };
    pr.body = pr.detail.get().map(|detail| t3_pr_code::suggest::Editing::new(detail.body.clone()));
    tx.animated();
    tx.focus("pr-body-field", false);
}

pub fn save_body(app: &mut App, tx: &mut Tx, key: &Key) {
    let edited = pr(app, key).and_then(|pr| pr.body.as_ref()).map(|edit| edit.text.text.clone());
    let Some(body) = edited else { return };
    update_body(app, tx, key, body);
}

pub fn toggle_task(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    shown: &str,
    offset: usize,
    checked: bool,
) {
    let Some(pr) = pr_mut(app, key) else { return };
    let Some(detail) = pr.detail.get() else { return };
    if pr.body.is_some() || pr.is_busy(BODY) || !logic::can_edit(detail) {
        return;
    }
    let current = pr.task_draft.as_deref().unwrap_or(&detail.body);
    if current != shown && detail.body != shown {
        return;
    }
    let Some(body) = task_body(current, offset, checked) else { return };
    tx.animated();
    if pr.task_draft.replace(body).is_none() {
        save_tasks(app, tx, key, shown.to_owned());
    }
}

// The host replaces the whole description. Even a strict detail read uses the server's
// cache, so invalidate it first and stop if the description changed under the checkboxes.
fn save_tasks(app: &mut App, tx: &mut Tx, key: &Key, base: String) {
    let Some(pr) = pr(app, key) else { return };
    let reference = pr.reference();
    let payload = json!({ "reference": reference });
    send(app, tx, key, "pullRequests.invalidate", payload, move |app, tx, key, result| {
        if let Err(error) = result {
            return task_failed(app, tx, key, error);
        }
        let fresh = merged(reference.clone(), json!({ "allowStale": false }));
        send(app, tx, key, "pullRequests.detail", fresh, move |app, tx, key, result| {
            write_tasks(app, tx, key, reference, base, result);
        });
    });
}

fn write_tasks(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    reference: Value,
    base: String,
    result: Result<Value, RpcError>,
) {
    let value = match result {
        Ok(value) => value,
        Err(error) => return task_failed(app, tx, key, error),
    };
    let Some(pr) = pr_mut(app, key) else { return };
    let Some(body) = pr.task_draft.clone() else { return };
    let fresh = serde_json::from_value::<Detail>(value).ok();
    let unchanged = pr.detail.get().is_some_and(|shown| {
        shown.body == base
            && fresh.is_some_and(|d| d.url == shown.url && d.body == base && logic::can_edit(&d))
    });
    if pr.reference() != reference || !unchanged {
        pr.task_draft = None;
        let message = t(app, "The description changed. Review it and try again.", &[]);
        toast(app, tx, Toast::error(message));
        state::load_detail(app, tx, key);
        return;
    }
    if body == base {
        pr.task_draft = None;
        return;
    }
    let payload = merged(reference, json!({ "body": body }));
    send(app, tx, key, "pullRequests.update", payload, move |app, tx, key, result| {
        if let Err(error) = result {
            return task_failed(app, tx, key, error);
        }
        edit_detail(app, key, |detail| {
            if detail.body == base {
                detail.body.clone_from(&body);
            }
        });
        let Some(pr) = pr_mut(app, key) else { return };
        if pr.task_draft.as_ref() == Some(&body) {
            pr.task_draft = None;
        } else if pr.task_draft.is_some() {
            save_tasks(app, tx, key, body);
        }
    });
}

#[test]
fn a_second_click_edits_the_pending_description() {
    let mut app = App::default();
    state::register(&mut app);
    let key = Key::new(&"home".into(), "https://github.com/acme/atlas/pull/482");
    let detail = json!({
        "body": "- [ ] one\n- [ ] two",
        "capabilities": { "edit": { "changeRequest": true } },
        "viewerPermissions": { "editChangeRequest": true }
    });
    state::seed(&mut app, &key, detail, json!({}), Value::Null, json!({}));
    let first = "- [x] one\n- [ ] two";
    pr_mut(&mut app, &key).unwrap().task_draft = Some(first.into());
    toggle_task(&mut app, &mut Tx::default(), &key, first, first.rfind('[').unwrap(), true);
    assert_eq!(pr(&app, &key).unwrap().task_draft.as_deref(), Some("- [x] one\n- [x] two"));
}

fn task_failed(app: &mut App, tx: &mut Tx, key: &Key, error: RpcError) {
    if let Some(pr) = pr_mut(app, key) {
        pr.task_draft = None;
    }
    say_failed(app, tx, "Could not save the description", REFUSED, &error);
}

fn task_body(shown: &str, offset: usize, checked: bool) -> Option<String> {
    match (shown.get(offset..offset + 3)?, checked) {
        ("[ ]" | "[~]", true) | ("[x]" | "[X]", false) => (),
        _ => return None,
    }
    let mut body = shown.to_owned();
    body.replace_range(offset + 1..offset + 2, if checked { "x" } else { " " });
    Some(body)
}

#[test]
fn only_changes_the_clicked_marker() {
    let body = "<!-- [ ] -->\r\n- [ ] one\r\n- [ ] two";
    let at = body.rfind('[').unwrap();
    let done = task_body(body, at, true).unwrap();
    assert_eq!(done, "<!-- [ ] -->\r\n- [ ] one\r\n- [x] two");
    assert_eq!(task_body(&done, at, false).as_deref(), Some(body));
    assert_eq!(task_body(&done, at, true), None);
}

fn update_body(app: &mut App, tx: &mut Tx, key: &Key, body: String) {
    let extra = json!({ "body": body });
    change(app, tx, key, BODY.into(), "pullRequests.update", extra, |app, tx, key, result| {
        match result {
            Ok(_) => {
                edit_detail(app, key, |detail| detail.body = body);
                if let Some(pr) = pr_mut(app, key) {
                    pr.body = None;
                }
            }
            Err(error) => {
                say_failed(app, tx, "Could not save the description", REFUSED, &error);
            }
        }
    });
}

const REFUSED: &str = "The host refused it. Check that you have write access to this repository.";

pub fn edit_comment_text(app: &mut App, tx: &mut Tx, key: &Key, comment: &Comment) {
    if let Some(pr) = pr_mut(app, key) {
        pr.comment =
            Some((comment.id.clone(), t3_pr_code::suggest::Editing::new(comment.body.clone())));
        tx.animated();
        tx.focus(format!("comment-{}-field", comment.id), false);
    }
}

pub fn save_comment(app: &mut App, tx: &mut Tx, key: &Key, kind: CommentKind) {
    let Some((id, body)) = pr(app, key)
        .and_then(|pr| pr.comment.as_ref())
        .map(|(id, edit)| (id.clone(), edit.text.text.clone()))
        .filter(|(_, body)| !body.trim().is_empty())
    else {
        return;
    };
    let extra = json!({ "commentId": id, "kind": kind, "body": body });
    let what = format!("comment-{id}");
    change(app, tx, key, what, "pullRequests.updateComment", extra, move |app, tx, key, result| {
        match result {
            Ok(_) => {
                edit_comment(app, key, &id, |comment| comment.body = body.clone());
                if let Some(pr) = pr_mut(app, key) {
                    pr.comment.take_if(|(open, _)| *open == id);
                }
            }
            Err(error) => say_failed(app, tx, "Could not save the comment", REFUSED, &error),
        }
    });
}

pub fn resolve(app: &mut App, tx: &mut Tx, key: &Key, thread: &str, resolved: bool) {
    let extra = json!({ "threadId": thread, "resolved": resolved });
    let (what, id) = (format!("resolve-{thread}"), thread.to_owned());
    let method = "pullRequests.setThreadResolution";
    change(app, tx, key, what, method, extra, move |app, tx, key, result| match result {
        Ok(_) => {
            edit_activity(app, key, |activity| {
                let threads =
                    activity.review_threads.iter_mut().chain(&mut activity.overview_threads);
                threads.filter(|it| it.id == id).for_each(|it| it.is_resolved = resolved);
            });
            // Settled cards start closed and open ones open, whatever they were before.
            if let Some(pr) = pr_mut(app, key) {
                pr.flipped.retain(|part| !part.ends_with(&id));
            }
        }
        Err(error) => {
            say_failed(app, tx, "The conversation could not be updated", REFUSED, &error);
        }
    });
}

/// `subject` is a comment, or None for the description.
pub fn react(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    subject: Option<String>,
    emoji: Emoji,
    on: bool,
) {
    let Some(pr) = pr_mut(app, key) else { return };
    let slot = (subject.clone().unwrap_or_default(), emoji);
    if pr.reacting.contains_key(&slot) {
        return;
    }
    pr.reacting.insert(slot.clone(), on);
    let mut payload = merged(pr.reference(), json!({ "content": emoji, "reacted": on }));
    if let Some(subject) = &subject {
        payload["subjectId"] = json!(subject);
    }
    tx.animated();
    send(app, tx, key, "pullRequests.setReaction", payload, move |app, tx, key, result| {
        let Some(pr) = pr_mut(app, key) else { return };
        pr.reacting.remove(&slot);
        let viewer = pr.detail.get().and_then(|detail| detail.viewer.clone()).unwrap_or_default();
        match (result, subject) {
            (Ok(_), Some(id)) => edit_comment(app, key, &id, |comment| {
                set_reaction(&mut comment.reactions, emoji, on, &viewer);
            }),
            (Ok(_), None) => edit_activity(app, key, |activity| {
                set_reaction(&mut activity.reactions, emoji, on, &viewer);
            }),
            (Err(error), _) => {
                let title = "The reaction could not be saved";
                say_failed(app, tx, title, "Something went wrong. Try again.", &error);
            }
        }
    });
}

pub fn set_reaction(reactions: &mut Vec<Reaction>, emoji: Emoji, on: bool, viewer: &str) {
    let at = reactions.iter().position(|it| it.content == emoji);
    let at = at.unwrap_or_else(|| {
        reactions.push(Reaction { content: emoji, ..Default::default() });
        reactions.len() - 1
    });
    let reaction = &mut reactions[at];
    if reaction.viewer_has_reacted != on {
        reaction.viewer_has_reacted = on;
        reaction.actors.retain(|actor| !actor.login.eq_ignore_ascii_case(viewer));
        if on {
            reaction.count += 1;
            reaction.actors.insert(0, Actor { login: viewer.to_owned(), ..Default::default() });
        } else {
            reaction.count = reaction.count.saturating_sub(1);
        }
    }
    reactions.retain(|it| it.count > 0);
}

pub fn allow_maintainers(app: &mut App, tx: &mut Tx, key: &Key, on: bool) {
    let extra = json!({ "maintainerCanModify": on });
    let what = "maintainers".to_owned();
    change(app, tx, key, what, "pullRequests.update", extra, move |app, tx, key, result| {
        match result {
            Ok(_) => edit_detail(app, key, |detail| detail.maintainer_can_modify = Some(on)),
            Err(error) => say_failed(app, tx, "Could not save maintainer access", REFUSED, &error),
        }
    });
}

pub const APPROVE: &str = "approve";

pub fn approve(app: &mut App, tx: &mut Tx, key: &Key) {
    let Some(pr) = pr(app, key) else { return };
    let mut extra = json!({ "verdict": Verdict::Approve, "body": "", "comments": [] });
    let shown = pr.detail.get().and_then(|detail| detail.head_sha.clone());
    if let Some(head) = pr.head.clone().or(shown) {
        extra["expectedHeadSha"] = json!(head);
    }
    let what = APPROVE.to_owned();
    change(app, tx, key, what, "pullRequests.submitReview", extra, |app, tx, key, result| {
        match result {
            Ok(_) => {
                let title = t(app, "Review submitted", &[]);
                toast(app, tx, Toast::success(title));
                state::refresh(app, tx, key);
            }
            Err(error) => {
                let title = "The review could not be submitted";
                say_failed(app, tx, title, "Something went wrong. Try again.", &error);
            }
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackStep {
    Merge,
    AutoMerge,
    CancelAutoMerge,
    Rebase,
}

/// Runs on several layers at once. `heads` pins each to the commit that was on screen.
pub fn run_on_stack(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    step: StackStep,
    target: u64,
    heads: Vec<(u64, String)>,
) {
    let method = merge_method(app, key);
    let Some(pr) = pr(app, key) else { return };
    let Some(stack) = pr.stack.get().and_then(Option::as_ref) else { return };
    let heads: Vec<Value> = heads
        .into_iter()
        .map(|(number, sha)| json!({ "number": number, "headSha": sha }))
        .collect();
    let mut extra = json!({ "number": target, "stackNumber": stack.number });
    if !heads.is_empty() {
        extra["expectedStackHeads"] = json!(heads);
    }
    let action = match step {
        StackStep::Merge => Action::Merge,
        StackStep::AutoMerge => Action::EnableAutoMerge,
        StackStep::CancelAutoMerge => Action::DisableAutoMerge,
        StackStep::Rebase => Action::UpdateBranch,
    };
    extra["action"] = json!(action);
    match step {
        StackStep::Merge | StackStep::AutoMerge => {
            extra["mergeMethod"] = json!(method);
            if let Some(head) = &pr.head {
                extra["expectedHeadSha"] = json!(head);
            }
        }
        StackStep::Rebase => extra["updateMethod"] = json!(UpdateMethod::Rebase),
        StackStep::CancelAutoMerge => {}
    }
    let what = STACK.to_owned();
    change(app, tx, key, what, "pullRequests.runAction", extra, move |app, tx, key, result| {
        let (done, failed, hint) = match step {
            StackStep::Merge => (
                Some("Stack merge request completed"),
                "Could not merge the stack",
                Failed::plain(Action::Merge).hint,
            ),
            StackStep::AutoMerge => (
                Some("Stack auto-merge enabled"),
                "Could not enable stack auto-merge",
                Failed::plain(Action::Merge).hint,
            ),
            StackStep::Rebase => (
                Some("Stack rebased"),
                "Could not rebase the stack",
                "The host refused the rebase. A rebase stops at the first commit that does not apply cleanly.",
            ),
            StackStep::CancelAutoMerge => (
                None,
                "Could not cancel stack auto-merge",
                "The host refused to cancel auto-merge. Refresh and try again.",
            ),
        };
        match result {
            Ok(_) => {
                if let Some(done) = done {
                    let title = t(app, done, &[]);
                    toast(app, tx, Toast::success(title));
                }
                if let Some(pr) = pr_mut(app, key).filter(|_| step == StackStep::Rebase) {
                    pr.head = None;
                }
            }
            Err(error) => {
                say_failed(app, tx, failed, hint, &error);
            }
        }
        state::refresh(app, tx, key);
    });
}

pub const STACK: &str = "stack";

/// The words on the merge button.
pub fn method_label(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Rebase => "Rebase and merge",
        MergeMethod::FastForward => "Fast-forward merge",
        MergeMethod::Merge | MergeMethod::Unknown => "Merge",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_selection_survives_restart_but_follows_the_project_default() {
        let folder = std::env::temp_dir().join(&*t3_store::new_id());
        let key = Key::new(&"here".into(), "https://github.com/acme/atlas/pull/1");
        let open = || {
            let mut app = App::default();
            t3_prefs::register_in(&mut app, &folder);
            state::register(&mut app);
            let detail = json!({
                "capabilities": { "mergeMethods": ["squash", "merge", "rebase"] },
                "mergeCapabilities": { "merge": true, "squash": true, "rebase": true },
            });
            state::seed(&mut app, &key, detail, json!({}), Value::Null, json!({}));
            app
        };
        let mut app = open();
        assert_eq!(merge_method(&app, &key), Some(MergeMethod::Merge));
        ui_state::set(&mut app, ui_state::PULL_REQUEST_MERGE_METHOD, &"invalid");
        assert_eq!(merge_method(&app, &key), Some(MergeMethod::Merge));
        choose_method(&mut app, &mut Tx::default(), &key, MergeMethod::Rebase);
        assert!(pr(&app, &key).unwrap().busy.is_empty());
        t3_prefs::flush(&app);
        drop(app);
        let reopened = open();
        assert_eq!(merge_method(&reopened, &key), Some(MergeMethod::Rebase));
        let project = Some(t3_prefs::types::MergeMethod::Squash);
        assert!(ui_state::merge_methods(&reopened, project).eq(["squash", "rebase"]));
        drop(reopened);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
