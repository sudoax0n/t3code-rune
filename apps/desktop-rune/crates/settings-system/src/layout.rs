//! A project's t3.json commands, shared by settings and the first worktree send.

use rune::Tx;
use serde::Deserialize;
use serde_json::{Value, json};
use t3_core::{App, RpcError};
use t3_prefs::{server, t};

#[derive(Clone, Deserialize)]
pub struct Command {
    kind: Kind,
    pub command: String,
    pub approved: bool,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Create,
    Remove,
}

impl Command {
    pub(crate) fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Create => "create",
            Kind::Remove => "remove",
        }
    }

    pub fn labels(&self) -> (&'static str, &'static str) {
        match self.kind {
            Kind::Create => (
                "Create command",
                "Runs when a worktree thread starts, and when its folder is restored",
            ),
            Kind::Remove => ("Remove command", "Runs when a thread's worktree is removed"),
        }
    }
}

pub fn read(
    app: &App,
    environment: &str,
    project: &str,
    then: impl FnOnce(&mut App, &mut Tx, Result<Vec<Command>, RpcError>) + Send + 'static,
) {
    let payload = json!({ "projectId": project });
    app.call(environment, "workspace.layoutCommands", payload, move |app, tx, answer| {
        let parsed = answer.map(|value| {
            value["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|it| Command::deserialize(it).ok())
                .collect()
        });
        then(app, tx, parsed);
    });
}

fn payload(project: &str, commands: &[Command], approve: bool) -> Value {
    let approvals: Vec<_> = commands
        .iter()
        .map(|command| {
            json!({
                "kind": command.kind(), "command": approve.then_some(&command.command)
            })
        })
        .collect();
    json!({ "projectId": project, "approvals": approvals })
}

/// Use the exact text the user saw, even if t3.json changed while the dialog was open.
pub fn save(
    app: &App,
    environment: &str,
    project: &str,
    commands: &[Command],
    approve: bool,
    then: impl FnOnce(&mut App, &mut Tx, Result<Value, RpcError>) + Send + 'static,
) {
    app.call(
        environment,
        "workspace.approveLayoutCommands",
        payload(project, commands, approve),
        then,
    );
}

/// Why the organization's policy keeps these commands from running.
pub fn denied(app: &App, environment: &str) -> Option<String> {
    let policy = server::config(app, environment)?.get("managedPolicy")?;
    if policy["limits"]["worktreeLayoutCommands"] != false {
        return None;
    }
    let organization = policy["organization"].as_str()?.to_owned();
    let words = "{organization}'s policy does not allow project worktree layout commands.";
    Some(t(app, words, &[("organization", organization.into())]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approves_the_displayed_text_verbatim_and_revokes_by_kind() {
        let shown = json!([{"kind":"create","command":"  first\nsecond  "},{"kind":"remove","command":"./clean"}]);
        let commands: Vec<_> = shown
            .as_array()
            .unwrap()
            .iter()
            .map(|it| {
                let mut entry = it.clone();
                entry["approved"] = false.into();
                Command::deserialize(entry).unwrap()
            })
            .collect();
        assert_eq!(payload("p", &commands, true), json!({"projectId":"p","approvals":shown}));
        assert_eq!(
            payload("p", &commands[1..], false)["approvals"],
            json!([{"kind":"remove","command":null}])
        );
    }
}
