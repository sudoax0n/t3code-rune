//! A thread remembers its branch even when another checkout changes the project folder.

use std::collections::HashSet;

use rune::{El, Tx, row, text};
use serde_json::json;
use t3_core::{App, ThreadRef};
use t3_prefs::t;
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, Toast, font, icon, toast};

use crate::{Branches, actions, checkout, place::Place};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Change {
    thread: ThreadRef,
    cwd: String,
    previous: String,
    current: String,
}

#[derive(Default)]
pub(crate) struct Notices {
    revealed: HashSet<Change>,
    dismissed: HashSet<Change>,
    pub(super) restoring: HashSet<ThreadRef>,
}

fn mismatch(app: &App, thread: &ThreadRef) -> Option<Change> {
    let place = Place::of(app, thread)?;
    if !place.started
        || place.draft.is_some()
        || place.worktree.is_some()
        || !app.environments.contains_key(place.environment())
        || app.get::<Branches>().holds.contains_key(thread)
    {
        return None;
    }
    let status = checkout::status(app, place.environment(), place.root())?;
    let current = status.branch.as_ref()?;
    let previous = place.branch?;
    if !status.is_repo || current.is_empty() || previous.is_empty() || current == previous {
        return None;
    }
    Some(Change {
        thread: thread.clone(),
        cwd: place.root().to_owned(),
        previous: previous.to_owned(),
        current: current.clone(),
    })
}

/// Reveal on the first words or attachment, and keep it visible if the draft is cleared.
pub fn branch_notice(app: &App, thread: &ThreadRef, has_content: bool) -> Option<El> {
    let change = mismatch(app, thread)?;
    let notices = &app.get::<Branches>().notices;
    if notices.dismissed.contains(&change) || !has_content && !notices.revealed.contains(&change) {
        return None;
    }
    let busy = notices.restoring.contains(thread);
    let args = [
        ("previous", change.previous.as_str().into()),
        ("current", change.current.as_str().into()),
    ];
    let title = t(app, "Branch changed from {previous}", &args);
    let help =
        t(app, "This thread last ran on {previous}. Sending will continue on {current}.", &args);
    let label = if busy { "Restoring..." } else { "Restore branch" };
    let pick = change.clone();
    let restore = Button::new(t(app, label, &[]))
        .key("restore-branch")
        .kind(ButtonKind::Ghost)
        .size(ButtonSize::Sm)
        .disabled(busy)
        .on_press(move |app, tx| restore(app, tx, &pick))
        .build(app);
    let hide = change.clone();
    let dismiss = Button::icon(Icon::X, t(app, "Dismiss branch change notice", &[]))
        .key("dismiss-branch")
        .kind(ButtonKind::Ghost)
        .size(ButtonSize::Sm)
        .on_press(move |app, tx| {
            app.get_mut::<Branches>().notices.dismissed.insert(hide.clone());
            tx.animated();
        })
        .build(app);
    let c = &app.colors;
    let line = row()
        .key(format!("branch-change-{}-{}", change.previous, change.current))
        .w_full()
        .pl(16.0)
        .pr(8.0)
        .py(8.0)
        .gap(6.0)
        .items_center()
        .role("alert")
        .child(icon(Icon::GitBranch, 16.0).color(c.text_muted))
        .child(row().w(0.0).grow(1.0).child(
            text(title).w_full().font(font::ROW).color(c.text).wrap().max_lines(3).help(help),
        ))
        .child(restore)
        .child(dismiss);
    let shown = change.clone();
    Some(
        line.on_mount(move |app: &mut App, _: &mut Tx| {
            app.get_mut::<Branches>().notices.revealed.insert(shown.clone());
        })
        .on_unmount(move |app: &mut App, _: &mut Tx| {
            // A later change back to the same branch should wait for a draft again.
            app.get_mut::<Branches>().notices.revealed.remove(&change);
        }),
    )
}

/// Require an explicit clean result from the same checkout, even if the live status was clean.
fn blocked(status: &serde_json::Value, current: &str) -> Option<&'static str> {
    if status["refName"] != current {
        Some("Branch changed")
    } else if status["hasWorkingTreeChanges"] != false {
        Some("Commit or stash your changes before switching branches.")
    } else {
        None
    }
}

fn restore(app: &mut App, tx: &mut Tx, change: &Change) {
    if mismatch(app, &change.thread).as_ref() != Some(change)
        || !app.get_mut::<Branches>().notices.restoring.insert(change.thread.clone())
    {
        return;
    }
    tx.animated();
    let input = json!({"cwd":change.cwd,"localOnly":true});
    let requested = change.clone();
    actions::request(
        app,
        tx,
        &change.thread.environment,
        "vcs.refreshStatus",
        input,
        move |app, tx, answer| {
            let change = requested;
            let thread = &change.thread;
            if mismatch(app, thread).as_ref() != Some(&change) {
                app.get_mut::<Branches>().notices.restoring.remove(thread);
                return;
            }
            let error = match answer {
                Err(error) => Some(error.to_string()),
                Ok(status) => blocked(&status, &change.current).map(|reason| t(app, reason, &[])),
            };
            if let Some(error) = error {
                app.get_mut::<Branches>().notices.restoring.remove(thread);
                let title = t(app, "Failed to switch checkout", &[]);
                return toast(app, tx, Toast::error(title).description(error));
            }
            // The thread is already on this branch. Only the checkout needs to move.
            let payload = json!({"cwd":change.cwd,"refName":change.previous});
            let picked = thread.clone();
            actions::request(
                app,
                tx,
                &thread.environment,
                "vcs.switchRef",
                payload,
                move |app, tx, result| {
                    app.get_mut::<Branches>().notices.restoring.remove(&picked);
                    if let Err(error) = result {
                        let title = t(app, "Failed to switch checkout", &[]);
                        toast(app, tx, Toast::error(title).description(error.to_string()));
                    }
                    checkout::refresh(app, &picked.environment, &change.cwd);
                    tx.animated();
                },
            );
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_restore_over_work_or_an_unexpected_checkout() {
        let clean = json!({"refName":"main","hasWorkingTreeChanges":false});
        assert!(blocked(&clean, "main").is_none());
        assert!(blocked(&clean, "another").is_some());
        assert!(blocked(&json!({"refName":"main","hasWorkingTreeChanges":true}), "main").is_some());
        assert!(blocked(&json!({"refName":"main"}), "main").is_some());
        assert!(blocked(&json!({"refName":null,"hasWorkingTreeChanges":false}), "main").is_some());
    }
}
