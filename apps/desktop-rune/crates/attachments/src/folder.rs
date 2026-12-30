//! Folders are not sent. Their path goes into the message, for a server that reads this
//! computer's files.

use std::path::PathBuf;

use rune::Tx;
use t3_core::{App, ThreadRef};
use t3_prefs::{keys, t, t_in};
use t3_ui::{Button, ButtonSize, Icon, MenuItem, Toast, menu, toast};

use crate::intake::{self, Incoming};

/// A folder to name at the end of what is being written. The page with the text hears it.
pub struct FolderAdded {
    pub thread: ThreadRef,
    /// The folder as messages write it, `[name](path)`.
    pub link: String,
}

/// Parts files from folders off the UI thread, and adds each its own way.
pub fn sort(app: &mut App, tx: &mut Tx, thread: &ThreadRef, paths: Vec<PathBuf>) {
    let Some(handle) = app.handle.clone() else { return add_files(app, tx, thread, paths) };
    let (window, to, all) = (app.window().cloned(), thread.clone(), paths.clone());
    let started = rune::task::spawn("attachments-sort", move || {
        let (folders, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
        handle.update(move |app: &mut App, tx: &mut Tx| {
            app.within(window.as_ref(), |app| {
                add_files(app, tx, &to, files);
                add_folders(app, tx, &to, folders);
            });
        });
    });
    if started.is_err() {
        add_files(app, tx, thread, all);
    }
}

fn add_files(app: &mut App, tx: &mut Tx, thread: &ThreadRef, files: Vec<PathBuf>) {
    if !files.is_empty() {
        intake::add(app, tx, thread, files.into_iter().map(Incoming::path).collect());
    }
}

fn add_folders(app: &mut App, tx: &mut Tx, thread: &ThreadRef, folders: Vec<PathBuf>) {
    if !folders.is_empty() && !t3_backend::shares_disk(app, &thread.environment) {
        let words = "Folders can only be referenced on a server running on this computer";
        let title = t(app, words, &[]);
        return toast(app, tx, Toast::error(title).key("folder-elsewhere"));
    }
    for folder in folders {
        let to = thread.clone();
        let window = app.window().cloned();
        let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned();
        t3_backend::path_on_server(app, tx, &thread.environment, &folder, move |app, tx, path| {
            app.within(window.as_ref(), |app| match path {
                Some(path) => {
                    let link = t3_composer_menus::file_link(&path);
                    app.emit(tx, FolderAdded { thread: to, link });
                }
                None => {
                    let name = [("name", name.into())];
                    let title = t(app, "Couldn't get the path of \"{name}\"", &name);
                    let help = t(app, "Type the folder path with @ instead.", &[]);
                    toast(app, tx, Toast::error(title).description(help));
                }
            });
        });
    }
}

/// The paperclip. It opens the file picker, or a menu where folders can be added too.
pub fn attach_button(
    app: &App,
    thread: &ThreadRef,
    secret: Option<fn(&mut App, &mut Tx, &ThreadRef)>,
) -> rune::El {
    let folders = t3_backend::shares_disk(app, &thread.environment);
    let label = if folders { "Attach files or a folder" } else { "Attach files" };
    let label = t(app, label, &[]);
    let button = Button::icon(Icon::Paperclip, label.clone())
        .key("attach-files")
        .size(ButtonSize::Sm)
        .tooltip(label);
    let to = thread.clone();
    if !folders && secret.is_none() {
        return button.on_press(move |app, tx| crate::choose(app, tx, &to)).build(app);
    }
    let key = format!("attach-{}-{}", thread.environment, thread.thread);
    menu(app, &key, button.build(app), |menu| {
        let files = t_in(app, "attach menu item, opens a file picker", "Files…", &[]);
        let files = MenuItem::new(files).icon(Icon::File);
        let files = match keys::label(app, "composer.attach") {
            Some(keys) => files.shortcut(keys),
            None => files,
        };
        let file_to = to.clone();
        let mut menu = menu.item(files.on_select(move |app, tx| crate::choose(app, tx, &file_to)));
        if folders {
            let folder = t_in(app, "attach menu item, opens a folder picker", "Folder…", &[]);
            let folder_to = to.clone();
            menu = menu.item(
                MenuItem::new(folder)
                    .icon(Icon::Folder)
                    .on_select(move |app, tx| choose_folder(app, tx, &folder_to)),
            );
        }
        if let Some(open) = secret {
            menu = menu.item(
                MenuItem::new(t(app, "Secret…", &[]))
                    .icon(Icon::KeyRound)
                    .on_select(move |app, tx| open(app, tx, &to)),
            );
        }
        menu
    })
}

fn choose_folder(app: &App, tx: &mut Tx, thread: &ThreadRef) {
    let thread = thread.clone();
    t3_ui::choose_folder(tx, &t(app, "Choose a folder", &[]), move |app, folder, tx| {
        add_folders(app, tx, &thread, vec![folder]);
    });
}
