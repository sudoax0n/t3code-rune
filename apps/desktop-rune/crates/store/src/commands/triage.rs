//! Settle and snooze made on a saved row. Replay only against a fresh snapshot, never
//! the cached row or our own optimistic edit.

use super::DISPATCH;
use super::organise::{show_settled, show_snoozed};
use crate::{Id, Shell, ShellChanged, Store, Thread, Timestamp, lanes, new_id, next_revision};
use rune::Tx;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use t3_core::{App, EnvironmentId, RpcError, ThreadRef};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
pub(crate) enum Action {
    Settle,
    Snooze(Timestamp),
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    environment: EnvironmentId,
    thread: Id,
    command: Id,
    action: Action,
    queued: Timestamp,
    latest_run: Option<Id>,
    seen: Value,
    attempted: bool,
    #[serde(skip, default = "next_revision")]
    overlay: u64,
    #[serde(skip)]
    sending: bool,
}

impl Entry {
    fn matches(&self, target: &ThreadRef) -> bool {
        self.environment == target.environment && self.thread == target.thread
    }

    fn show(&self, shell: &mut Shell) {
        let (action, when) = (self.action, self.queued);
        shell.show(self.overlay, self.thread.clone(), move |row, _, accepted| {
            match action {
                Action::Settle => show_settled(row, when, accepted),
                Action::Snooze(until) => show_snoozed(row, when, accepted, until),
            }
            // The reply can beat the row. Until the stream catches up, the old row is
            // still the only one we could compare another offline change against.
            row.pending_triage = true;
        });
    }

    fn payload(&self) -> Value {
        let mut command = json!({ "commandId": self.command, "threadId": self.thread });
        match self.action {
            Action::Settle => {
                command["type"] = "thread.settle".into();
                // A run can start after our last shell check but before the server acts.
                if let Some(run) = &self.latest_run {
                    command["expectedLatestRunId"] = json!(run);
                }
            }
            Action::Snooze(until) => {
                command["type"] = "thread.snooze".into();
                command["snoozedUntil"] = json!(until);
            }
        }
        command
    }

    fn applies(&self, shell: &Shell, now: Timestamp) -> bool {
        let Some(row) = shell.confirmed(&self.thread) else {
            return false;
        };
        if row.latest_run_id != self.latest_run || seen(&row) != self.seen || row.is_archived() {
            return false;
        }
        match self.action {
            Action::Settle => {
                !row.is_settled()
                    && row.pending_runtime_request.is_none()
                    && !row.status.is_active()
            }
            Action::Snooze(until) => {
                until > now && row.snoozed_until != Some(until) && shell.can_snooze(&row, now)
            }
        }
    }
}

// A rename should not cancel the action. New work, a question or another device moving
// the thread should. Match the shell fields compared by the desktop outbox.
fn seen(row: &Thread) -> Value {
    json!([
        row.project_id,
        row.created_at,
        row.status,
        row.item_count,
        row.pending_runtime_request.as_ref().map(|it| &it.id),
        row.pending_guest_message_count,
        row.settled_override,
        row.settled_at,
        row.unsettled_at,
        row.snoozed_until,
        row.snoozed_at,
        row.pinned_at,
        row.pin_order_key,
        row.active_order_key
    ])
}

#[derive(Default)]
pub(crate) struct Outbox {
    file: Option<PathBuf>,
    entries: Vec<Entry>,
    unreadable: bool,
}

impl Outbox {
    pub(crate) fn load(file: PathBuf) -> Self {
        let entries = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
            Err(_) => None,
        };
        Self {
            file: Some(file),
            unreadable: entries.is_none(),
            entries: entries.unwrap_or_default(),
        }
    }

    fn save(&self) -> Result<(), RpcError> {
        // This file can be the only copy of an offline change. Never replace it
        // with an empty queue after an I/O or decoding failure.
        if self.unreadable {
            return Err(RpcError::Failed(
                json!({"message":"Could not read pending changes on this device."}),
            ));
        }
        let Some(file) = &self.file else {
            return Err(RpcError::Disconnected("not connected to the server".into()));
        };
        let data = serde_json::to_vec(&self.entries).map_err(std::io::Error::other);
        data.and_then(|bytes| crate::saved::replace(file, &bytes)).map_err(|_| {
            RpcError::Failed(json!({"message":"Could not save the change for later sync."}))
        })
    }

    pub(crate) fn forget(&mut self, environment: &str) {
        let count = self.entries.len();
        self.entries.retain(|entry| &*entry.environment != environment);
        if self.entries.len() != count {
            let _ = self.save();
        }
    }

    pub(crate) fn restore(&self, environment: &str, shell: &mut Shell) {
        for entry in self.entries.iter().filter(|entry| &*entry.environment == environment) {
            entry.show(shell);
        }
    }
}

pub(super) fn offline(app: &App, target: &ThreadRef) -> bool {
    let store = app.get::<Store>();
    !lanes::is_connected(app, &target.environment)
        || store.shell(&target.environment).is_some_and(|shell| {
            shell.is_stale()
                || (!shell.synchronized && store.triage.entries.iter().any(|it| it.matches(target)))
        })
}

pub(super) fn queue(
    app: &mut App,
    tx: &mut Tx,
    target: &ThreadRef,
    action: Action,
) -> Result<(), RpcError> {
    let store = app.get_mut::<Store>();
    let Some(shell) = store.environments.get_mut(&target.environment) else {
        return Err(RpcError::Disconnected("not connected to the server".into()));
    };
    let Some(row) = shell.confirmed(&target.thread) else {
        return Err(RpcError::Disconnected("not connected to the server".into()));
    };
    let out = &mut store.triage;
    let previous = out.entries.iter().position(|it| it.matches(target));
    let waiting_for_row = previous.is_none()
        && shell.thread(&target.thread).is_some_and(|shown| shown.pending_triage);
    if waiting_for_row
        || previous.is_some_and(|i| {
            let old = &out.entries[i];
            old.sending || (old.action == Action::Settle && action != Action::Settle)
        })
    {
        return Err(RpcError::Failed(
            json!({"message":"This thread already has a pending change."}),
        ));
    }
    let entry = Entry {
        environment: target.environment.clone(),
        thread: target.thread.clone(),
        action,
        command: new_id(),
        latest_run: row.latest_run_id.clone(),
        seen: seen(&row),
        queued: Timestamp::now(),
        attempted: previous.is_some_and(|i| {
            let old = &out.entries[i];
            old.attempted && (old.action == Action::Settle) == (action == Action::Settle)
        }),
        overlay: next_revision(),
        sending: false,
    };
    if !entry.applies(shell, entry.queued) {
        return Err(RpcError::Failed(
            json!({"message":"This change cannot be made while offline."}),
        ));
    }
    let old = previous.map(|i| out.entries.swap_remove(i));
    out.entries.push(entry.clone());
    if let Err(error) = out.save() {
        out.entries.pop();
        out.entries.extend(old);
        return Err(error);
    }
    if let Some(old) = old {
        shell.settled(old.overlay, None);
    }
    entry.show(shell);
    app.emit(tx, ShellChanged(target.environment.clone()));
    Ok(())
}

pub(super) fn cancel(
    app: &mut App,
    tx: &mut Tx,
    target: &ThreadRef,
    settle: bool,
) -> Result<bool, RpcError> {
    let store = app.get_mut::<Store>();
    let out = &mut store.triage;
    let Some(index) = out
        .entries
        .iter()
        .position(|it| it.matches(target) && (it.action == Action::Settle) == settle)
    else {
        return Ok(false);
    };
    let old = out.entries.swap_remove(index);
    if let Err(error) = out.save() {
        out.entries.push(old);
        return Err(error);
    }
    if let Some(shell) = store.environments.get_mut(&target.environment) {
        shell.settled(old.overlay, None);
    }
    app.emit(tx, ShellChanged(target.environment.clone()));
    // A lost reply does not mean the server missed the command. Send a real undo in that case.
    Ok(!old.attempted)
}

pub(crate) fn check_replay(app: &App, command: &Id) -> Result<(), RpcError> {
    let store = app.get::<Store>();
    let Some(entry) = store.triage.entries.iter().find(|it| &it.command == command) else {
        return Err(RpcError::Interrupted);
    };
    // A job can wait behind another command across a disconnect. Keep it queued
    // until the replacement stream has sent the snapshot and its catch-up events.
    let Some(shell) = store.shell(&entry.environment).filter(|shell| shell.synchronized) else {
        return Err(RpcError::Interrupted);
    };
    if !entry.applies(shell, Timestamp::now()) {
        return Err(RpcError::Failed(Value::Null));
    }
    Ok(())
}

pub(crate) fn replay(app: &mut App, tx: &mut Tx, environment: &EnvironmentId) {
    let store = app.get_mut::<Store>();
    let Some(shell) = store.environments.get_mut(environment).filter(|shell| shell.synchronized)
    else {
        return;
    };
    let out = &mut store.triage;
    let now = Timestamp::now();
    let mut send = Vec::new();
    let before = out.entries.len();
    out.entries.retain_mut(|entry| {
        if entry.environment != *environment || entry.sending {
            return true;
        }
        if !entry.applies(shell, now) {
            shell.settled(entry.overlay, None);
            return false;
        }
        send.push(entry.clone());
        entry.attempted = true;
        entry.sending = true;
        true
    });
    if send.is_empty() && before == out.entries.len() {
        return;
    }
    if out.save().is_err() {
        for entry in &mut out.entries {
            if let Some(old) = send.iter().find(|pending| pending.command == entry.command) {
                entry.attempted = old.attempted;
                entry.sending = false;
            }
        }
        return;
    }
    for entry in send {
        let lane = (environment.clone(), entry.thread.clone());
        let command = entry.command.clone();
        let mut job = lanes::Job::new(DISPATCH, entry.payload(), move |app, tx, result| {
            let store = app.get_mut::<Store>();
            let out = &mut store.triage;
            let Some(index) = out.entries.iter().position(|it| it.command == entry.command) else {
                return;
            };
            if matches!(result, Err(RpcError::Disconnected(_) | RpcError::Interrupted)) {
                out.entries[index].sending = false;
                return;
            }
            out.entries.swap_remove(index);
            let _ = out.save();
            if let Some(shell) = store.environments.get_mut(&entry.environment) {
                let sequence = result.ok().map(|reply| reply["sequence"].as_u64().unwrap_or(0));
                shell.settled(entry.overlay, sequence);
                app.emit(tx, ShellChanged(entry.environment));
            }
        });
        job.replay = Some(command);
        lanes::push(app, tx, lane, job);
    }
}
