//! An answer to one message. The message stands over the text until the answer is sent, and leads it
//! from then on. Follows `replyTo` in `composerDraftStore.ts`.

use rune::{El, Tx, col, row, text};
use serde_json::{Value, json};
use t3_core::{App, ThreadRef};
use t3_prefs::{t, t_in};
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, font, icon};

use crate::{Composer, saved, tokens};

/// Makes the next message answer another. `record` is the `response` record that names it.
pub fn reply_to(app: &mut App, tx: &mut Tx, thread: &ThreadRef, record: Value) {
    app.get_mut::<Composer>().draft_mut(thread).reply = Some(record);
    saved::touch(app, thread);
    crate::focus(app, tx, thread);
    tx.animated();
}

pub(crate) fn is_set(app: &App, thread: &ThreadRef) -> bool {
    app.get::<Composer>().drafts.get(thread).is_some_and(|draft| draft.reply.is_some())
}

fn cancel(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    app.get_mut::<Composer>().draft_mut(thread).reply = None;
    saved::touch(app, thread);
    tx.animated();
}

/// Escape in an empty box. True when there was a reply to call off.
pub(crate) fn escape(app: &mut App, tx: &mut Tx, thread: &ThreadRef) -> bool {
    let cancels = is_set(app, thread) && crate::is_empty(app, thread);
    if cancels {
        cancel(app, tx, thread);
    }
    cancels
}

/// The message that is sent: a link to what it answers, then its own words.
pub fn lead(record: &Value, prompt: &str) -> String {
    let field = |name: &str| record[name].as_str().unwrap_or_default();
    format!("{} {prompt}", tokens::context_link(field("label"), "response", field("contextId")))
}

/// The context of a message with the record of what it answers.
pub(crate) fn with_record(context: Option<Value>, record: &Value) -> Value {
    let mut context = context.unwrap_or_else(|| json!({ "version": 1, "records": [] }));
    if let Some(records) = context["records"].as_array_mut() {
        records.insert(0, record.clone());
    }
    context
}

pub(crate) fn banner(app: &App, thread: &ThreadRef) -> Option<El> {
    let c = &app.colors;
    let record = app.get::<Composer>().drafts.get(thread)?.reply.as_ref()?;
    let to = t_in(app, "banner title; the message being replied to follows", "Replying to", &[]);
    let said = record["citation"]["text"].as_str().unwrap_or_default().to_owned();
    let of = thread.clone();
    let close = Button::icon(Icon::X, t(app, "Cancel reply", &[]))
        .key("cancel-reply")
        .kind(ButtonKind::GhostMuted)
        .size(ButtonSize::Sm)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            cancel(app, tx, &of);
            crate::focus(app, tx, &of);
        });
    let words = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(text(to).font(font::ROW).color(c.text))
        .child(text(said).font(font::SMALL).color(c.text_muted).truncate());
    let words = if let Some(quote) = t3_core::citation::Citation::response(record) {
        words
            .key("reply-source")
            .role("button")
            .focusable(true)
            .cursor(rune::Cursor::Pointer)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                app.emit(tx, t3_core::citation::Reveal(quote.clone()))
            })
    } else {
        words
    };
    Some(
        row()
            .w_full()
            .pl(16.0)
            .pr(8.0)
            .py(8.0)
            .gap(8.0)
            .items_center()
            .child(icon(Icon::Reply, 16.0).color(c.text_muted))
            .child(words)
            .child(close.build(app)),
    )
}
