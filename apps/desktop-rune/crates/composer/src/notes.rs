//! Notes attached to a draft that their source can still update or remove.

use rune::Tx;
use t3_core::{App, ThreadRef};

use crate::{Composer, Draft, input, saved, tokens};

/// The draft returned after a failed send or queue edit. Its source lines may have moved.
pub struct Restored(pub ThreadRef);

pub fn add(app: &mut App, tx: &mut Tx, thread: &ThreadRef, label: &str, body: &str) -> String {
    let id = input::add_context(app, tx, thread, label, body);
    crate::focus(app, tx, thread);
    id
}

fn ranges(draft: &Draft, id: &str) -> Vec<std::ops::Range<usize>> {
    draft
        .edit
        .pills()
        .filter(|(_, link)| tokens::context_id(link) == Some(id))
        .map(|(range, _)| range)
        .collect()
}

pub fn contains(app: &App, thread: &ThreadRef, id: &str) -> bool {
    app.get::<Composer>().drafts.get(thread).is_some_and(|draft| {
        draft.edit.pills().any(|(_, link)| tokens::context_id(link) == Some(id))
    })
}

/// An idle file still owns line anchors while a chip may return to its draft.
pub fn pending(app: &App, thread: &ThreadRef, id: &str) -> bool {
    let composer = app.get::<Composer>();
    contains(app, thread, id)
        || composer.aside.get(thread).is_some_and(|aside| !ranges(&aside.draft, id).is_empty())
        || composer.sending.iter().filter_map(std::sync::Weak::upgrade).any(|context| {
            context["records"]
                .as_array()
                .is_some_and(|records| records.iter().any(|record| record["contextId"] == id))
        })
}

pub fn remove(app: &mut App, tx: &mut Tx, thread: &ThreadRef, id: &str) {
    let Some(draft) = app.get_mut::<Composer>().drafts.get_mut(thread) else { return };
    let found = ranges(draft, id);
    if found.is_empty() {
        return;
    }
    draft.edit.undo_group(|edit| {
        for range in found.into_iter().rev() {
            edit.set_selection(range.start, range.end);
            edit.insert("");
        }
    });
    input::changed(app, tx, thread);
}

pub fn update(app: &mut App, thread: &ThreadRef, id: &str, label: &str, body: &str) {
    let Some(draft) = app.get_mut::<Composer>().drafts.get_mut(thread) else { return };
    if rewrite(draft, id, label, body) {
        saved::touch(app, thread);
    }
}

fn rewrite(draft: &mut Draft, id: &str, label: &str, body: &str) -> bool {
    let found = ranges(draft, id);
    if found.is_empty() {
        return false;
    }
    let Some(record) = draft
        .contexts
        .iter_mut()
        .find(|record| record["contextId"] == id && record["kind"] == "note")
    else {
        return false;
    };
    if record["label"] == label && record["payload"]["text"] == body {
        return false;
    }
    if record["label"] != label {
        let link = tokens::context_link(label, "note", id);
        let edit = &mut draft.edit;
        for range in found.into_iter().rev() {
            let adjust = |byte: usize| {
                if byte >= range.end { byte - range.len() + label.len() } else { byte }
            };
            let (anchor, focus) = (adjust(edit.anchor), adjust(edit.focus));
            edit.replace_with_pill(range, link.clone(), label);
            edit.set_selection(anchor, focus);
        }
        record["label"] = label.into();
    }
    record["payload"]["text"] = body.into();
    true
}
