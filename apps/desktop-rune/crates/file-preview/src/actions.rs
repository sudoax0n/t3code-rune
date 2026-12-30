//! The buttons at the end of the header.

use rune::{El, Tx};
use t3_core::intent::{OpenPanel, Panel};
use t3_core::{App, RpcError, ThreadRef};
use t3_files::open_in;
use t3_prefs::{t, ui_state};
use t3_ui::{ButtonSize, Icon, Toast, choose_save_path, copy_button, toast};

use crate::asset::{self, Purpose};
use crate::header::tool;
use crate::kind::Kind;
use crate::state::{Content, FileKey, Files, OpenFile};
use crate::{attachment, editor, text};

/// Where the choice between a rendered view and its source is kept, and what it starts as.
fn setting(kind: Kind) -> Option<(&'static str, bool)> {
    match kind {
        Kind::Markdown => Some(("t3code.renderMarkdown", false)),
        Kind::Html => Some(("t3code.renderBrowserFile", true)),
        Kind::Table => Some(("t3code.renderTable", true)),
        Kind::Mermaid => Some(("t3code.renderMermaid", true)),
        _ => None,
    }
}

/// Whether the file has a view besides its text.
fn can_render(file: &OpenFile) -> bool {
    let Content::Text(text) = &file.content else { return false };
    if file.kind == Kind::Html {
        return !text.truncated && (text.page.is_some() || t3_web_view::frames_supported());
    }
    // The start of a table would read as all of it.
    let whole = !(text.truncated && file.kind == Kind::Table);
    whole && setting(file.kind).is_some()
}

/// Whether the file shows as a page, table or drawing rather than as its text. Attachments start
/// as that whatever is chosen for a project's files.
pub fn is_rendered(app: &App, key: &FileKey, file: &OpenFile) -> bool {
    let chosen = || {
        let (setting, start) = setting(file.kind)?;
        Some(ui_state::get::<bool>(app, setting).unwrap_or(start))
    };
    can_render(file) && !file.source && (key.attachment.is_some() || chosen().unwrap_or(false))
}

fn toggle_rendered(app: &mut App, key: &FileKey) {
    let Some(file) = app.get::<Files>().file(key) else { return };
    let (setting, rendered) = (setting(file.kind), is_rendered(app, key, file));
    if key.attachment.is_none()
        && let Some((setting, _)) = setting
    {
        ui_state::set(app, setting, &!rendered);
    }
    let Some(file) = app.get_mut::<Files>().file_mut(key) else { return };
    file.source = key.attachment.is_some() && rendered;
    if let Content::Text(text) = &mut file.content
        && !rendered
    {
        match file.kind {
            Kind::Table => text.table = Some(text.edit.text.as_bytes().into()),
            Kind::Html if text.saves.is_pending() => {
                text.page = t3_documents::Html::read(text.edit.text.as_bytes());
            }
            _ => {}
        }
    }
}

pub fn buttons(app: &App, thread: &ThreadRef, key: &FileKey, file: Option<&OpenFile>) -> Vec<El> {
    let Some(file) = file else { return Vec::new() };
    let mut buttons = Vec::new();
    let rendered = is_rendered(app, key, file);
    let content = match &file.content {
        Content::Text(text) => Some(text),
        _ => None,
    };
    if content.is_some() && !rendered {
        let wrapped = editor::wraps(app, file);
        let label = if wrapped { "Disable word wrap" } else { "Enable word wrap" };
        let of = key.clone();
        let wrap = tool("wrap", Icon::WrapText, t(app, label, &[])).pressed(wrapped);
        buttons.push(wrap.on_press(move |app, _| {
            if let Some(file) = app.get_mut::<Files>().file_mut(&of) {
                file.wrap = Some(!wrapped);
            }
        }));
    }
    if can_render(file) {
        let label = match (file.kind, rendered) {
            (Kind::Html, true) => "Show HTML source",
            (Kind::Html, false) => "Show rendered page",
            (Kind::Mermaid, true) => "Show Mermaid source",
            (Kind::Mermaid, false) => "Show rendered diagram",
            (Kind::Table, true) => "Show source",
            (Kind::Table, false) => "Show table",
            (_, true) => "Show markdown source",
            (_, false) => "Show rendered markdown",
        };
        let mark = match file.kind {
            _ if rendered => Icon::Code2,
            Kind::Table => Icon::Table2,
            _ => Icon::Eye,
        };
        let of = key.clone();
        let toggle = tool("rendered", mark, t(app, label, &[])).pressed(rendered);
        buttons.push(toggle.on_press(move |app, tx| {
            if app.get::<Files>().find.is_open(&of) {
                crate::find::close(app, tx);
            }
            toggle_rendered(app, &of);
        }));
    }
    let open_in = || open_in::control(app, "file-open-in", &key.target(Some(file)));
    let open_in = key.attachment.is_none().then(open_in);
    let buttons = buttons.into_iter().map(|button| button.build(app));
    let mut buttons: Vec<El> = open_in.into_iter().chain(buttons).collect();
    let copies = match &file.content {
        Content::Text(text) => !text.truncated && !text.edit.text.is_empty(),
        Content::Large(_) => true,
        _ => false,
    };
    if copies {
        let of = key.clone();
        let id = format!("{}:copy", key.id());
        let label = t(app, "Copy contents", &[]);
        let copy = copy_button(app, &id, &label, ButtonSize::Compact, move |app| {
            match app.get::<Files>().file(&of).map(|file| &file.content) {
                Some(Content::Text(content)) => text::restore(&content.loaded, &content.edit.text),
                Some(Content::Large(large)) => large.text.to_string(),
                _ => String::new(),
            }
        });
        buttons.push(copy.help(label));
    }
    let is_pdf = key.path.to_ascii_lowercase().ends_with(".pdf");
    if key.attachment.is_none() && (file.kind == Kind::Html || is_pdf) {
        let of = key.clone();
        let label = t(app, "Open file in preview browser", &[]);
        let open = tool("browser", Icon::Globe, label);
        let owner = thread.clone();
        buttons.push(open.on_press(move |app, _| open_in_browser(app, &owner, &of)).build(app));
    }
    let label = if file.saving_copy { "Preparing file…" } else { "Save file" };
    let of = key.clone();
    let save = tool("save", Icon::Download, t(app, label, &[])).busy(file.saving_copy);
    buttons.push(save.on_press(move |_, tx| save_copy(tx, &of)).build(app));
    if key.attachment.is_some() {
        buttons.push(attachment::add_button(app, thread, key, file));
    }
    buttons
}

pub fn reason(app: &App, error: &RpcError) -> String {
    let said = match error {
        RpcError::Failed(error) => error["message"].as_str(),
        _ => None,
    };
    said.map_or_else(|| t(app, "Please try again.", &[]), str::to_owned)
}

pub fn open_in_browser(app: &mut App, thread: &ThreadRef, key: &FileKey) {
    let thread = thread.clone();
    // Pages in the project may load what sits beside them; other files stand alone.
    let purpose = if key.is_host() { Purpose::Page } else { Purpose::ProjectPage };
    asset::create(app, &thread.clone(), key, purpose, move |app, tx, asset| match asset {
        Ok(asset) => {
            app.emit(tx, OpenPanel { thread, panel: Panel::Browser { url: Some(asset.url) } });
        }
        Err(error) => {
            let title = t(app, "Unable to open file in browser", &[]);
            let toasted = Toast::error(title).description(reason(app, &error));
            toast(app, tx, toasted);
        }
    });
}

/// Saves the file as it is on the server to a place the person picks.
fn save_copy(tx: &mut Tx, key: &FileKey) {
    let of = key.clone();
    choose_save_path(tx, "Save file", key.name(), move |app, to, _| {
        let Some(file) = app.get_mut::<Files>().file_mut(&of) else { return };
        file.saving_copy = true;
        let thread = file.thread.clone();
        asset::create(app, &thread, &of.clone(), Purpose::Attachment, move |app, tx, asset| {
            match asset {
                Ok(asset) => {
                    asset::save(app, asset.url, to, move |app, tx, saved| {
                        saved_copy(app, tx, &of, saved);
                    });
                }
                Err(error) => {
                    let reason = reason(app, &error);
                    saved_copy(app, tx, &of, Err(reason));
                }
            }
        });
    });
}

fn saved_copy(app: &mut App, tx: &mut Tx, key: &FileKey, result: Result<(), String>) {
    if let Some(file) = app.get_mut::<Files>().file_mut(key) {
        file.saving_copy = false;
    }
    if let Err(reason) = result {
        let title = t(app, "Could not download file", &[]);
        toast(app, tx, Toast::error(title).description(reason));
    }
}
