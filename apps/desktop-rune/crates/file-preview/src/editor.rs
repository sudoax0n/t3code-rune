//! The code editor: colours, line numbers, wrapping, find marks, and lines brought into view.

use rune::{Cx, El, Key, KeyEvent, LineFill, TextStyle, Tx, el};
use rune_kit::{CodeEditor, GutterEvent, GutterPhase};
use t3_core::{App, ThreadRef};
use t3_prefs::{client, t};
use t3_settings_appearance::library::syntax_theme;

use crate::state::{Content, FileKey, Files, OpenFile, TextFile};
use crate::{find, large, selection, text, write};

pub const CODE: TextStyle = TextStyle::new(12.0, 400.0).lh(18.0).mono();

pub fn editor_key(key: &FileKey) -> String {
    format!("{}:editor", key.id())
}

/// Where Rune puts the editor's own scroller: inside the one that holds its scroll bar.
fn scroll_key(key: &FileKey) -> String {
    format!("{}/scroll-scroll-area/scroll", editor_key(key))
}

pub fn wraps(app: &App, file: &OpenFile) -> bool {
    file.wrap.unwrap_or(client::settings(app).word_wrap)
}

/// The name syntax colouring and the agent know this file's language by.
pub fn language(key: &FileKey) -> Option<&'static str> {
    rune_kit::syntax::lang_for_path(&key.path)
}

pub fn can_edit(app: &App, key: &FileKey, text: &TextFile) -> bool {
    !text.read_only && app.get::<Files>().can_write(key)
}

pub fn task_handler(key: FileKey, revision: u64) -> t3_markdown::TaskChange {
    std::rc::Rc::new(move |app, tx, at, checked| {
        // A reload or a new edit may have moved a different marker to this byte.
        let Some(text) = app.get::<Files>().text(&key) else { return };
        if text.edit.content_revision() != revision || !can_edit(app, &key, text) {
            return;
        }
        if let Some(text) = app.get_mut::<Files>().text_mut(&key)
            && set_task(&mut text.edit, at, checked)
        {
            write::edited(app, tx, &key);
        }
    })
}

fn set_task(edit: &mut rune::TextEdit, at: usize, checked: bool) -> bool {
    let Some([b'[', mark @ (b' ' | b'x' | b'X' | b'~'), b']', ..]) = edit.text.as_bytes().get(at..)
    else {
        return false;
    };
    if matches!(mark, b'x' | b'X') == checked {
        return false;
    }
    let (anchor, focus) = (edit.anchor, edit.focus);
    edit.set_selection(at + 1, at + 2);
    edit.insert(if checked { "x" } else { " " });
    edit.set_selection(anchor, focus);
    true
}

pub fn view(
    app: &App,
    cx: &mut Cx<App>,
    thread: &ThreadRef,
    key: &FileKey,
    file: &OpenFile,
    text: &TextFile,
) -> El {
    let c = &app.colors;
    let mut shown: Vec<_> =
        text.comments.entries.iter().filter(|it| it.shown(app, thread)).collect();
    let mut editor = CodeEditor::new(&text.edit)
        .key(editor_key(key))
        .label(t(app, "File contents", &[]))
        .language_opt(language(key).map(str::to_owned))
        .style(CODE)
        .line_numbers(true)
        .wrap_anywhere(wraps(app, file))
        .plain()
        .padding(12.0, 8.0)
        .scroll_bar(true)
        .highlight_active_line(false)
        .spellcheck(false)
        .selection_color(c.selection)
        .syntax_theme(syntax_theme(app))
        .read_only(!can_edit(app, key, text))
        .layout_handle(&text.layout)
        .text_highlights(
            app.get::<Files>()
                .find
                .near(key)
                .into_iter()
                .map(|(range, active)| find::highlight(app, range, active)),
        );
    let mut cards = Vec::new();
    if let Some([_, top, width, height]) = cx.layout(&body_key(key)) {
        let mut available = width;
        if !shown.is_empty() {
            // Keep code and line numbers intact. The editor has no space between logical rows.
            shown.sort_by_key(|it| it.bytes.end);
            let margin = (width * 0.4).min(240.0);
            available -= margin;
            let input = format!("{}/body/code-pane/input", scroll_key(key));
            if let Some([_, origin, ..]) = cx.window_layout(&input) {
                cards = crate::comments::cards(
                    app,
                    text,
                    &shown,
                    [available, origin - top, margin, height],
                );
            }
        }
        editor = editor.width(Some(available)).height(height);
    }
    if let Some((start, end)) = file.marked_lines()
        && text.commenting.as_ref().is_none_or(|form| {
            form.detached.is_none() && form.owner.as_ref().is_none_or(|owner| owner == thread)
        })
    {
        let bytes = text::line_bytes(&text.edit.text, start, end);
        let fill = LineFill::new(bytes.start, bytes.end).bg(c.row_selected).radius(0.0);
        editor = editor.line_fill(fill).line_fills_include_gutter(true);
    }
    for comment in &shown {
        let bytes = &comment.bytes;
        let fill = LineFill::new(bytes.start, bytes.end).bg(c.row_selected).radius(0.0);
        editor = editor.line_fill(fill).line_fills_include_gutter(true);
    }
    let editor = wire(editor, thread, key).build(&app.kit);
    let of = key.clone();
    el().key(body_key(key))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_wheel(move |app: &mut App, _, _| {
            selection::scrolled(app, &of);
            false
        })
        .child(editor)
        .children(cards)
        .children(find::bar(app, key))
        .children(selection::overlay(app, cx, thread, key, text))
}

/// The box the editor fills.
pub fn body_key(key: &FileKey) -> String {
    format!("{}:body", key.id())
}

fn wire(editor: CodeEditor, thread: &ThreadRef, key: &FileKey) -> CodeEditor {
    let owner = thread.clone();
    let lens = key.clone();
    let changed = key.clone();
    let selected = key.clone();
    let keys = key.clone();
    let left = key.clone();
    let gutter = key.clone();
    editor
        .on_edit_opt(move |app: &mut App| {
            app.get_mut::<Files>().text_mut(&lens).map(|text| &mut text.edit)
        })
        .on_change(move |app: &mut App, tx| write::edited(app, tx, &changed))
        .on_input_selection(move |app: &mut App, _| selection::changed(app, &selected))
        .on_key(move |app: &mut App, event, tx| on_key(app, tx, &keys, event))
        .on_blur(move |app: &mut App, _| write::flush(app, &left))
        .on_gutter_press(move |app: &mut App, event: GutterEvent, tx| {
            if app.get::<Files>().file(&gutter).is_some_and(OpenFile::writing_comment) {
                return true;
            }
            match event.phase {
                GutterPhase::Down | GutterPhase::Move => {
                    selection::select_lines(app, &gutter, event.anchor_line, event.line);
                }
                GutterPhase::Up => selection::comment(app, tx, &owner, &gutter),
                GutterPhase::Cancel => {
                    selection::dismiss(app, tx, &gutter);
                }
            }
            true
        })
}

/// Keys shared by the editor and the views without one.
pub fn on_key(app: &mut App, tx: &mut Tx, key: &FileKey, event: &KeyEvent) -> bool {
    match &event.key {
        Key::Command('f') if !event.mods.shift && !event.mods.alt => find::open(app, tx, key),
        // Saving is automatic; the shortcut only skips the wait.
        Key::Command('s') if !event.mods.shift && !event.mods.alt => write::flush(app, key),
        // The focused form handles Escape itself. Another thread can show this file too.
        Key::Escape if !app.get::<Files>().file(key).is_some_and(OpenFile::writing_comment) => {
            return selection::dismiss(app, tx, key);
        }
        _ => return false,
    }
    true
}

/// Scrolls so that the text at `byte` sits in the middle.
pub fn center(tx: &mut Tx, key: &FileKey, byte: usize) {
    let (scroll, key) = (scroll_key(key), key.clone());
    tx.read_layout(scroll.clone(), move |app: &mut App, rect: Option<[f32; 4]>, tx: &mut Tx| {
        let Some([.., height]) = rect else { return };
        let Some(text) = app.get::<Files>().text(&key) else { return };
        if let Some(y) = text.layout.y_for_byte(byte) {
            tx.scroll_to_instant(scroll, 0.0, (y - height / 2.0).max(0.0));
        }
    });
}

/// Brings the asked-for line into view once the text has been laid out.
pub fn settle_reveal(app: &App, cx: &mut Cx<App>, key: &FileKey, file: &OpenFile) {
    if file.reveal.is_none() || file.loading {
        return;
    }
    let scroll = match &file.content {
        Content::Text(_) => Some(scroll_key(key)),
        Content::Large(_) => Some(large::scroll_key(key)),
        _ => None,
    };
    if scroll.is_some_and(|scroll| cx.layout(&scroll).is_none()) {
        return;
    }
    let Some(handle) = &app.handle else { return };
    let key = key.clone();
    handle.update(move |app: &mut App, tx: &mut Tx| {
        let Some(file) = app.get_mut::<Files>().file_mut(&key) else { return };
        let Some(line) = file.reveal else { return };
        match &mut file.content {
            Content::Text(text) => {
                // The next frame asks again.
                if text.layout.snapshot().is_none() || !text.layout.is_wrap_settled() {
                    return;
                }
                let last = text.edit.text.bytes().filter(|byte| *byte == b'\n').count() as u32 + 1;
                let line = line.clamp(1, last);
                let start = text::line_bytes(&text.edit.text, line, line).start;
                text.edit.set_caret(start);
                (file.reveal, file.marked) = (None, Some(line));
                center(tx, &key, start);
            }
            Content::Large(text) => {
                let line = line.clamp(1, text.lines() as u32);
                (file.reveal, file.marked) = (None, Some(line));
                large::center(tx, &key, line as usize - 1);
            }
            _ => file.reveal = None,
        }
    });
}

#[cfg(test)]
mod task_tests {
    use super::*;

    #[test]
    fn changing_a_task_is_one_undoable_byte_edit() {
        let source = "Résumé\n- [ ] one\n  - [X] two";
        let mut edit = rune::TextEdit::new(source);
        let at = source.find("[X]").unwrap();
        assert!(!set_task(&mut edit, at - 1, false));
        assert!(set_task(&mut edit, at, false));
        assert_eq!(edit.text, source.replace("[X]", "[ ]"));
        assert!(!set_task(&mut edit, at, false));
        edit.undo();
        assert_eq!(edit.text, source);
    }
}
