//! Picks an image in the project as its icon.

use std::rc::Rc;
use std::time::Duration;

use rune::{El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, icon, row, text};
use serde_json::json;
use t3_core::{App, EnvironmentId};
use t3_prefs::t;
use t3_sidebar_chrome::Member;
use t3_store::ProjectChange;
use t3_ui::{Dialog, FieldSize, Icon, after, font, search_input};

use super::update;
use crate::pages::words;

const DIALOG: &str = "project-file-picker";
const LIST: &str = "project-files";
const LIMIT: usize = 50;
const ROW_HEIGHT: f32 = 40.0;

struct Search {
    title: String,
    members: Vec<Member>,
    environment: EnvironmentId,
    cwd: String,
    query: TextEdit,
    /// Counts searches, so an old answer cannot replace a newer one.
    asked: u64,
    pending: bool,
    paths: Rc<[String]>,
    error: Option<String>,
    at: usize,
}

#[derive(Default)]
struct Picker(Option<Search>);

pub fn register(app: &mut App) {
    app.insert(Picker::default());
}

fn edit(app: &mut App) -> Option<&mut Search> {
    app.get_mut::<Picker>().0.as_mut()
}

pub fn open(app: &mut App, tx: &mut Tx, title: &str, members: &[Member]) {
    let Some(first) = members.first() else { return };
    app.get_mut::<Picker>().0 = Some(Search {
        title: title.to_owned(),
        environment: first.environment.clone(),
        cwd: first.project.workspace_root.clone(),
        members: members.to_vec(),
        query: TextEdit::new(""),
        asked: 0,
        pending: true,
        paths: Rc::default(),
        error: None,
        at: 0,
    });
    t3_ui::open(app, tx, DIALOG);
    ask(app);
}

/// Waits a moment after typing before it asks.
fn typed(app: &mut App, tx: &mut Tx) {
    let Some(search) = edit(app) else { return };
    // The first result is the one lit when the answer comes.
    tx.scroll_to_instant(LIST, 0.0, 0.0);
    search.asked += 1;
    search.pending = true;
    let asked = search.asked;
    after(app, Duration::from_millis(120), move |app, _| {
        if edit(app).is_some_and(|search| search.asked == asked) {
            ask(app);
        }
    });
}

fn ask(app: &mut App) {
    let Some(search) = edit(app) else { return };
    let asked = search.asked;
    let payload = json!({
        "cwd": search.cwd,
        "query": search.query.text.trim(),
        "limit": LIMIT,
        "kind": "file",
        "imageOnly": true,
    });
    let environment = search.environment.clone();
    app.call(&environment, "projects.searchEntries", payload, move |app, _, answer| {
        let answer = answer.map_err(|error| words::why(app, &error));
        let Some(search) = edit(app).filter(|search| search.asked == asked) else { return };
        search.pending = false;
        search.at = 0;
        match answer {
            Ok(found) => {
                let entries = found["entries"].as_array().into_iter().flatten();
                let paths = entries.filter_map(|entry| entry["path"].as_str().map(str::to_owned));
                search.paths = paths.collect();
                search.error = None;
            }
            Err(error) => {
                search.paths = Rc::default();
                search.error = Some(error);
            }
        }
    });
}

fn choose(app: &mut App, tx: &mut Tx, at: usize) {
    let Some(search) = edit(app).filter(|search| !search.pending) else { return };
    let Some(path) = search.paths.get(at).cloned() else { return };
    let members = search.members.clone();
    let change = ProjectChange {
        project_icon: Some(None),
        favicon_path: Some(Some(path)),
        ..Default::default()
    };
    t3_ui::close(app, tx, DIALOG);
    update(app, tx, &members, &change, "Failed to update project icon");
}

pub fn dialog(app: &App) {
    let Some(search) = &app.get::<Picker>().0 else { return };
    let label = t(app, "Choose project icon", &[]);
    Dialog::new(DIALOG, label).width(560.0).height(460.0).build(app, |dialog| {
        let field = search_input(&search.query, t(app, "Search image files…", &[]), FieldSize::Md)
            .autofocus()
            .on_edit_opt(|app: &mut App| edit(app).map(|search| &mut search.query))
            .on_change(typed)
            .on_key_preview(|app: &mut App, event: &KeyEvent, tx: &mut Tx| {
                let Some(search) = edit(app) else { return false };
                let last = search.paths.len().saturating_sub(1);
                match event.key {
                    Key::Down => search.at = (search.at + 1).min(last),
                    Key::Up => search.at = search.at.saturating_sub(1),
                    _ => return false,
                }
                if let Some(path) = search.paths.get(search.at) {
                    tx.scroll_into_view_in(LIST, row_key(path));
                }
                true
            })
            .on_submit(|app: &mut App, tx: &mut Tx| {
                if let Some(at) = edit(app).map(|search| search.at) {
                    choose(app, tx, at);
                }
            })
            .build(&app.kit);
        dialog.child(col().w_full().gap(10.0).child(field).child(list(app, search)))
    });
}

fn row_key(path: &str) -> String {
    format!("file:{path}")
}

fn list(app: &App, search: &Search) -> El {
    let c = &app.colors;
    if search.paths.is_empty() {
        let searching = !search.query.text.trim().is_empty();
        let words = match (&search.error, search.pending, searching) {
            (Some(error), ..) => error.clone(),
            (_, true, true) => t(app, "Searching project files…", &[]),
            (_, true, false) => t(app, "Indexing project files…", &[]),
            (_, false, true) => t(app, "No matching image files.", &[]),
            (_, false, false) => t(app, "No image files found.", &[]),
        };
        let words = text(words).font(font::ROW).color(c.text_muted).wrap();
        return col().w_full().py(32.0).items_center().child(words);
    }
    let title = text(search.title.clone()).font(font::SMALL_MEDIUM).color(c.text_faint).truncate();
    let (paths, keys) = (search.paths.clone(), search.paths.clone());
    let (environment, cwd, lit) = (search.environment.clone(), search.cwd.clone(), search.at);
    // Only the rows that show are built, so only their pictures are fetched.
    let rows = col().w_full().growth(GrowthSpec::default()).virtual_rows(
        paths.len(),
        ROW_HEIGHT,
        move |_: &App, at| row_key(&keys[at]).into(),
        move |app: &App, at| file(app, &environment, &cwd, &paths[at], at, at == lit),
    );
    col()
        .key(LIST)
        .w_full()
        .h(340.0)
        .scroll(ScrollSpec::default())
        .child(title.px(10.0).pb(4.0))
        .child(rows)
}

fn file(app: &App, environment: &EnvironmentId, cwd: &str, path: &str, at: usize, lit: bool) -> El {
    let c = &app.colors;
    let name = path.rsplit('/').next().unwrap_or(path).to_owned();
    let glyph = icon(Icon::Image.glyph(), 16.0).color(c.text_faint);
    let row = row()
        .w_full()
        .h(ROW_HEIGHT)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(6.0)
        .role("option")
        .label(path.to_owned())
        .cursor(rune::Cursor::Pointer)
        .on_press(move |app: &mut App, tx: &mut Tx| choose(app, tx, at))
        .child(t3_images::file(app, environment, cwd, path, 24.0, glyph))
        .child(
            col()
                .min_w(0.0)
                .shrink()
                .child(text(name).font(font::ROW).color(c.text).truncate())
                .child(text(path.to_owned()).font(font::TINY).color(c.text_faint).truncate()),
        );
    if lit { row.fill(c.accent_soft()) } else { row.hover_fill(c.hover()) }
}
