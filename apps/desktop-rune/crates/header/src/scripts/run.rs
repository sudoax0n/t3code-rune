//! Running a script in a terminal of the thread, and knowing when it still runs.

use rune::Tx;
use serde_json::json;
use t3_core::intent::{OpenPanel, Panel};
use t3_core::{App, ThreadRef};
use t3_prefs::ui_state;
use t3_store::{Id, ProjectScript};
use t3_ui::{Toast, toast};

use super::last_run_key;
use crate::{Header, folder, thread_and_project};

pub fn is_running(app: &App, thread: &ThreadRef, script: &Id) -> bool {
    let ran_in = &app.get::<Header>().scripts.ran_in;
    let id = ran_in.get(&(thread.clone(), script.clone()));
    id.is_some_and(|id| t3_terminal::is_busy(app, thread, id))
}

pub fn run(app: &mut App, tx: &mut Tx, thread: &ThreadRef, script: &ProjectScript) {
    launch(app, tx, thread, &script.command, Some(script));
}

/// A command from chat never replaces the last project script.
pub(super) fn launch(
    app: &mut App,
    tx: &mut Tx,
    thread: &ThreadRef,
    command: &str,
    script: Option<&ProjectScript>,
) {
    let Some((found, project)) = thread_and_project(app, thread) else { return };
    let cwd = folder(found, project);
    let mut variables = json!({ "T3CODE_PROJECT_ROOT": project.workspace_root });
    if let Some(worktree) = &found.worktree_path {
        variables["T3CODE_WORKTREE_PATH"] = json!(worktree);
    }
    let (worktree, project) = (found.worktree_path.clone(), project.id.clone());
    let ends_with_thread = script.is_some_and(|script| script.stop_on_settle == Some(true));

    // A second click while the terminal is opening must not submit the command twice.
    let pending = script.is_none().then(|| (thread.clone(), command.to_owned()));
    if let Some(key) = &pending
        && !app.get_mut::<Header>().scripts.launching.insert(key.clone())
    {
        return;
    }
    let terminal = if script.is_some() {
        t3_terminal::script_terminal(app, thread, ends_with_thread)
    } else {
        t3_terminal::command_terminal(app, thread)
    };
    if let Some(script) = script {
        let ran_in = &mut app.get_mut::<Header>().scripts.ran_in;
        ran_in.insert((thread.clone(), script.id.clone()), terminal.clone());
        ui_state::set(app, &last_run_key(&project), &script.id.to_string());
    }
    tx.animated();

    let mut open = json!({
        "threadId": thread.thread,
        "terminalId": terminal,
        "cwd": cwd,
        "worktreePath": worktree,
        "cols": 120,
        "rows": 30,
        "env": variables,
    });
    if ends_with_thread {
        open["stopOnSettle"] = json!(true);
    }
    // Only project scripts get a leading space to keep them out of shell history.
    let typed = if script.is_some() {
        format!(" {}\r", command.replace("\r\n", "\r").replace('\n', "\r"))
    } else {
        format!("{command}\r")
    };
    let write = json!({ "threadId": thread.thread, "terminalId": terminal, "data": typed });
    let thread = thread.clone();
    let name = script.map(|it| it.name.clone());
    let finish = move |app: &mut App, tx: &mut Tx, error: Option<t3_core::RpcError>| {
        if let Some(key) = pending {
            app.get_mut::<Header>().scripts.launching.remove(&key);
        }
        if let Some(error) = error {
            let title = match name {
                Some(name) => t3_prefs::t!(app, "Failed to run script \"{name}\".", name = name),
                None => t3_prefs::t!(app, "Failed to run command in terminal."),
            };
            toast(app, tx, Toast::error(title).description(error.to_string()));
        }
    };
    let preview = script
        .filter(|it| it.auto_open_preview == Some(true))
        .and_then(|it| it.preview_url.clone());
    app.call(&thread.environment.clone(), "terminal.open", open, move |app, tx, opened| {
        if let Err(error) = opened {
            return finish(app, tx, Some(error));
        }
        let panel = Panel::Terminal { terminal: Some(terminal) };
        app.emit(tx, OpenPanel { thread: thread.clone(), panel });
        app.call(&thread.environment.clone(), "terminal.write", write, move |app, tx, written| {
            if let Err(error) = written {
                return finish(app, tx, Some(error));
            }
            finish(app, tx, None);
            if let Some(url) = preview {
                app.emit(tx, OpenPanel { thread, panel: Panel::Browser { url: Some(url) } });
            }
        });
    });
}
