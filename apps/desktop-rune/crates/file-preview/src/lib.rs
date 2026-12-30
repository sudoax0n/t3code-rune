//! Views and edits one file in the right panel.
//!
//! [`panel`] draws any file of a thread's project, or of its computer, by what it is: code in an
//! editor that saves on its own, markdown, pictures, sound, video, fonts, archives, databases, and
//! everything `t3-documents` knows. Open files are kept by project and path, so a file shown
//! from two threads of one project is one draft. [`crate::save::Saves`] decides when a draft is
//! written; the server's revision check decides whether it may replace what is on disk.

use rune::{Cx, El, ScrollSpec, Transition, Tx, col, el, row};
use t3_core::intent::{AttachedFile, Connected, OpenPanel, Panel};
use t3_core::{App, ThreadRef};
use t3_store::DetailChanged;

mod actions;
mod archive;
mod asset;
mod attachment;
mod comments;
mod database;
mod dialog;
mod editor;
mod explorer;
mod find;
mod header;
mod html;
mod kind;
mod large;
mod load;
mod media;
mod menu;
mod packed;
mod picture;
mod save;
mod selection;
mod sqlite;
mod state;
mod states;
mod text;
mod write;

pub use write::{before_quit, flush_all};

use kind::Kind;
use state::{Content, FileKey, Files, OpenFile, TextFile, locate, work_seen};

/// Emitted when the first change to a file starts a draft.
pub struct Editing(pub ThreadRef);

pub fn register(app: &mut App) {
    app.insert(Files::default());
    app.insert(html::Pages::default());
    app.on::<t3_composer::notes::Restored>(|app, _, restored| comments::restored(app, &restored.0));
    app.insert(t3_markdown::FileMenu(menu::items));
    app.get_mut::<Files>().explorer = explorer::Explorer::saved(app);
    dialog::register(app);
    // Shortcuts run before the focused view sees the key, so leave find to the file.
    t3_prefs::keys::only_when(app, "chat.find", |app, tx| !is_text_focused(app, tx));
    app.on::<Connected>(|app, tx, Connected(environment)| {
        let files = app.get_mut::<Files>();
        files.grants.remove(environment);
        files.asking_grants.remove(environment);
        // What was asked before the connection dropped will not be answered.
        for (key, file) in files.open.iter_mut().filter(|(key, _)| key.environment == *environment)
        {
            file.outdate(key);
            file.loading = false;
        }
        write::resume(app, tx, environment);
    });
    app.on::<DetailChanged>(|app, _, DetailChanged(thread)| {
        let Some(seen) = work_seen(app, thread) else { return };
        for (key, file) in &mut app.get_mut::<Files>().open {
            if file.thread == *thread && file.seen.as_ref() != Some(&seen) {
                file.outdate(key);
                file.seen = Some(seen.clone());
            }
        }
    });
    app.on::<t3_files::Refreshed>(|app, _, t3_files::Refreshed(thread)| {
        let Some(folder) = locate(app, thread, "") else { return };
        for (key, file) in &mut app.get_mut::<Files>().open {
            file.stale |= key.environment == folder.environment && key.cwd == folder.cwd;
        }
    });
    app.on::<OpenPanel>(|app, tx, open| {
        if let Panel::File { path, line: Some(line) } = &open.panel {
            reveal(app, tx, &open.thread, path, *line);
        }
    });
}

/// Brings a line, counted from 1, into view and marks it, now or once the file has loaded.
pub fn reveal(app: &mut App, tx: &mut Tx, thread: &ThreadRef, path: &str, line: u32) {
    let Some(key) = locate(app, thread, path) else { return };
    if app.get::<Files>().file(&key).is_none() {
        load::load(app, tx, &key, thread);
    }
    if let Some(file) = app.get_mut::<Files>().file_mut(&key) {
        file.reveal = Some(line.max(1));
        file.source = true;
    }
}

/// Opens the file, at the line it is marked at, in the person's preferred editor. False when that
/// editor cannot.
pub fn open_in_editor(app: &mut App, tx: &mut Tx, thread: &ThreadRef, path: &str) -> bool {
    let target = locate(app, thread, path).map(|key| {
        let file = app.get::<Files>().file(&key);
        key.target(file)
    });
    target.is_some_and(|target| t3_files::open_in::open_preferred(app, tx, &target))
}

/// Whether the file holds changes that are not on disk yet.
pub fn is_pending(app: &App, thread: &ThreadRef, path: &str) -> bool {
    let key = locate(app, thread, path);
    key.and_then(|key| app.get::<Files>().file(&key)).is_some_and(OpenFile::has_draft)
}

/// Saves waiting changes now. Call it when the file's tab closes.
pub fn flush(app: &mut App, thread: &ThreadRef, path: &str) {
    if let Some(key) = locate(app, thread, path) {
        write::flush(app, &key);
    }
}

pub fn panel(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, path: &str) -> El {
    match locate(app, thread, path) {
        Some(key) => page(app, cx, thread, key, false),
        None => blank(app).child(states::loading(app)),
    }
}

/// A file on one of the thread's messages.
pub fn attachment(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, file: AttachedFile) -> El {
    page(app, cx, thread, FileKey::attachment(thread, file), false)
}

fn blank(app: &App) -> El {
    col().w_full().h_full().min_h(0.0).fill(app.colors.canvas)
}

fn page(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, key: FileKey, dialog: bool) -> El {
    let page = blank(app);
    let files = app.get::<Files>();
    if files.touch(&key)
        && let Some(handle) = &app.handle
    {
        let (key, thread) = (key.clone(), thread.clone());
        handle.update(move |app: &mut App, tx| load::load(app, tx, &key, &thread));
    }
    let file = files.file(&key);
    let Some(may_read) = files.may_read(&key) else {
        if !app.environments.contains_key(&key.environment) {
            let message = t3_prefs::t(app, "This environment is not connected.", &[]);
            return page.child(states::failure(app, &key, message, false));
        }
        return page.child(states::checking(app));
    };
    if !may_read {
        let message = t3_prefs::t(app, "This connection cannot read host files.", &[]);
        return page.child(states::failure(app, &key, message, false));
    }
    let is_folder = file.is_some_and(|file| {
        matches!(file.content, Content::ProjectFolder(_) | Content::HostFolder { .. })
    });
    let content = match file {
        Some(file) => {
            editor::settle_reveal(app, cx, &key, file);
            body(app, cx, thread, &key, file, dialog)
        }
        None => states::loading(app),
    };
    let (shown, of) = (key.clone(), thread.clone());
    let hidden = key.clone();
    let content = col()
        .key(key.id())
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .transition(Transition::none())
        .on_mount(move |app: &mut App, tx: &mut Tx| {
            // A file that comes back into view may have changed since it was read.
            let files = app.get_mut::<Files>();
            *files.mounted.entry(shown.clone()).or_default() += 1;
            let file = files.file_mut(&shown);
            if let Some(file) = file.filter(|file| !file.loading) {
                file.outdate(&shown);
            }
            if !dialog && !shown.is_host() {
                t3_files::follow(app, tx, &of, &shown.path);
            }
        })
        .on_unmount(move |app: &mut App, _| Files::unmount(app, &hidden))
        .child(content);
    if is_folder {
        return page.child(content.w_full().min_h(0.0));
    }
    let header = (!dialog).then(|| header::view(app, cx, thread, &key, file));
    let strips = file.map(|file| states::strips(app, &key, file)).unwrap_or_default();
    // Outside the file's own key, so it holds still from one file to the next.
    let tree = if dialog { None } else { explorer::beside(app, cx, thread, &key) };
    let main = row().key(explorer::ROW).w_full().grow(1.0).min_h(0.0);
    let main = main.child(content).children(tree);
    let keys = key.clone();
    page.children(header).children(strips).child(main).on_key(
        move |app: &mut App, event, tx: &mut Tx| {
            has_text(app, &keys) && editor::on_key(app, tx, &keys, event)
        },
    )
}

/// Whether the file shows text that the editor's keys, such as find, work on.
fn has_text(app: &App, key: &FileKey) -> bool {
    app.get::<Files>().file(key).is_some_and(|file| {
        matches!(file.content, Content::Large(_))
            || matches!(file.content, Content::Text(_))
                && (file.kind == Kind::Markdown || !actions::is_rendered(app, key, file))
    })
}

fn is_text_focused(app: &App, tx: &Tx) -> bool {
    let mut shown = app.get::<Files>().mounted.keys();
    shown.any(|key| tx.focus_within(&key.id()) && has_text(app, key))
}

fn body(
    app: &App,
    cx: &mut Cx<App>,
    thread: &ThreadRef,
    key: &FileKey,
    file: &OpenFile,
    dialog: bool,
) -> El {
    match &file.content {
        Content::ProjectFolder(path) => t3_files::folder(app, thread, path),
        Content::HostFolder { root, list } => {
            let folder = FileKey { path: root.clone(), ..key.clone() };
            list.view(app, thread, &folder, file)
        }
        Content::Loading => states::loading(app),
        Content::Failed(failed) => states::failed(app, key, failed),
        Content::Text(text) if actions::is_rendered(app, key, file) => {
            rendered(app, cx, key, file, text, dialog)
        }
        Content::Text(text) => editor::view(app, cx, thread, key, file, text),
        Content::Large(large) => large::page(app, key, large),
        Content::Document(bytes) => {
            let viewer = t3_documents::viewer(app, cx, &key.path, bytes);
            el().w_full().grow(1.0).min_h(0.0).child(viewer)
        }
        Content::Image { image, zoom } => picture::image(app, cx, key, key.name(), image, zoom),
        Content::Media(media) => media::view(app, cx, key, media),
        Content::Font(families) => picture::typeface(app, key, families),
        Content::Archive(view) => packed::view(app, cx, key, view),
        Content::Database(view) => database::view(app, key, view),
    }
}

fn rendered(
    app: &App,
    cx: &mut Cx<App>,
    key: &FileKey,
    file: &OpenFile,
    text: &TextFile,
    dialog: bool,
) -> El {
    let scroll = format!("{}:rendered:scroll", key.id());
    let width = 760.0;
    if file.kind == Kind::Html {
        return html::page(app, cx, key, file, text);
    }
    if let Some(bytes) = text.table.as_ref().filter(|_| file.kind == Kind::Table) {
        let viewer = t3_documents::viewer(app, cx, &key.path, bytes);
        return el().w_full().grow(1.0).min_h(0.0).child(viewer);
    }
    let id = format!("{}:rendered", key.id());
    let drawing;
    let source = if file.kind == Kind::Mermaid {
        drawing = format!("```mermaid\n{}\n```", text.edit.text.trim_end());
        &drawing
    } else {
        &text.edit.text
    };
    let path = key.absolute();
    let folder = path.rfind(['/', '\\']).map_or("", |at| &path[..at]);
    // An attachment lies in no folder, so its links to files lead nowhere.
    let thread = key.attachment.is_none().then_some(&file.thread);
    let task = if file.kind == Kind::Markdown && editor::can_edit(app, key, text) {
        Some(editor::task_handler(key.clone(), text.edit.content_revision()))
    } else {
        None
    };
    let marks = find::marks(app, key);
    let page =
        t3_markdown::document(app, cx, &id, source, thread, folder, dialog, task, marks.as_ref());
    let page = document(scroll, el().w_full().max_w(width).child(page));
    if file.kind != Kind::Markdown {
        return page;
    }
    let total = marks.as_ref().map_or(0, t3_thread_find::Marks::count);
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .children(find::rendered_bar(app, key, total))
        .child(page.focusable(true).no_focus_ring())
}

fn document(key: String, page: El) -> El {
    let page = col().w_full().items_center().px(24.0).py(20.0).child(page);
    let scroll = col().key(key).w_full().grow(1.0).min_h(0.0);
    scroll.scroll(ScrollSpec::default()).child(page)
}
