//! New threads that were written but not sent, for lists of them.

use rune::Tx;
use t3_core::{App, Route, ThreadRef};
use t3_prefs::{client, t};
use t3_store::Id;
use t3_ui::{Confirm, confirm};

use crate::home::{self, Home};
use crate::{Composer, saved, tokens};

/// A new thread with something in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Unsent {
    pub thread: ThreadRef,
    pub project: Id,
    /// The first line of the message, as a person reads it. Empty when there are only files.
    pub line: String,
    pub attachments: usize,
}

/// Every new thread with something in it, the last used first.
pub fn unsent(app: &App) -> Vec<Unsent> {
    let composer = app.get::<Composer>();
    let read = |home: &Home| {
        let thread = home.thread_ref();
        let prompt = composer.drafts.get(&thread).filter(|it| !it.is_empty()).map(|it| it.prompt());
        let line = prompt.as_deref().map(line_of).unwrap_or_default();
        let attachments = t3_attachments::count(app, &thread);
        let line = if line.is_empty() && attachments == 0 {
            if !t3_terminal::has_sessions(app, &thread) {
                return None;
            }
            t(app, "Terminal", &[])
        } else {
            line
        };
        Some(Unsent { thread, project: home.project.clone(), line, attachments })
    };
    composer.homes.iter().filter_map(read).collect()
}

/// Throws a new thread away with everything in it. The home page gets an empty one.
pub fn discard_unsent(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    if crate::is_unsent(app, thread)
        && t3_terminal::has_sessions(app, thread)
        && client::settings(app).confirm_terminal_close
    {
        let thread = thread.clone();
        let question = Confirm::new(t(app, "Discard draft", &[]))
            .body(t(app, "This stops the running process and clears its history.", &[]))
            .action(t(app, "Discard draft", &[]))
            .danger()
            .on_confirm(move |app, tx| {
                if crate::is_unsent(app, &thread) {
                    discard(app, tx, &thread);
                }
            });
        return confirm(app, tx, question);
    }
    discard(app, tx, thread);
}

fn discard(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    if crate::is_unsent(app, thread) && t3_terminal::has_sessions(app, thread) {
        let owner = thread.clone();
        let text = crate::text(app, thread);
        let attachments = t3_attachments::item_keys(app, thread);
        return t3_terminal::close_sessions(app, thread, move |app, tx| {
            // The reply can arrive after another edit, a new shell or a successful send.
            if crate::is_unsent(app, &owner)
                && !t3_terminal::has_sessions(app, &owner)
                && crate::text(app, &owner) == text
                && t3_attachments::item_keys(app, &owner) == attachments
            {
                remove(app, tx, &owner);
            }
        });
    }
    remove(app, tx, thread);
}

fn remove(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    app.get_mut::<Composer>().drafts.remove(thread);
    saved::forget(app, thread);
    t3_attachments::discard(app, tx, thread);
    t3_branch::end_draft(app, thread);
    t3_model_picker::discard_draft(app, thread);
    let was_shown = app.route == Route::Home && crate::current(app).as_ref() == Some(thread);
    home::remove(app, tx, thread);
    if was_shown {
        app.emit(tx, crate::NewThreadShown);
    }
    tx.animated();
}

/// Whether the draft can be dropped without losing a message, attachment or shell.
pub fn is_blank(app: &App, thread: &ThreadRef) -> bool {
    crate::is_empty(app, thread)
        && t3_attachments::count(app, thread) == 0
        && !t3_terminal::has_sessions(app, thread)
}

/// Lets go of a new thread that was begun in a tab and never written in.
pub fn discard_if_blank(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    if home::is_in_tab(app, thread) && is_blank(app, thread) {
        discard_unsent(app, tx, thread);
    }
}

/// The first line of what is written in a thread's composer, as a person reads it.
pub fn first_line(app: &App, thread: &ThreadRef) -> String {
    let draft = app.get::<Composer>().drafts.get(thread).filter(|draft| !draft.is_empty());
    draft.map(|draft| line_of(&draft.prompt())).unwrap_or_default()
}

fn line_of(prompt: &str) -> String {
    let line = prompt.trim().lines().next().unwrap_or_default();
    let mut words = String::with_capacity(line.len());
    let mut at = 0;
    for token in tokens::find(line, false) {
        words.push_str(&line[at..token.range.start]);
        words.push_str(&token.label);
        at = token.range.end;
    }
    words.push_str(&line[at..]);
    words.chars().take(200).collect()
}
