//! The link under the pointer: found in the output, checked with the server when it is a path,
//! and opened with Control (Command on a Mac) and a click.

use std::ops::Range;
use std::time::{Duration, Instant};

use rune::Tx;
use serde_json::{Value, json};
use t3_core::App;
use t3_core::intent::{OpenPanel, Panel};
use t3_ghostty::Wide;
use t3_port_forward::open_link;
use t3_prefs::client::{BrowserLinkTarget, settings};

use crate::emulator::Engine;
use crate::links;
use crate::session::{self, Key};
use crate::state::{self, Terminals};

/// A build can create or delete a file, so an answer about one is good for this long.
const FRESH: Duration = Duration::from_secs(10);
/// A program can print one endless line.
const MAX_WRAPPED: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Url(String),
    File { path: String, line: Option<u32> },
}

/// What the server said about a path.
#[derive(Clone, Copy, Debug)]
pub struct Checked {
    asked: Instant,
    /// `true` for a folder. `None` while unanswered, or when nothing is there.
    folder: Option<bool>,
}

/// Ranges of columns, each in a row of the buffer.
pub type Cells = Vec<(usize, Range<usize>)>;

/// A line of output joined over the rows it wraps, with the cell each byte came from.
fn joined(engine: &Engine, at: usize) -> (String, Vec<(usize, usize)>) {
    let wraps = |row: usize| engine.row(row).is_some_and(|(_, wraps)| wraps);
    let mut row = at;
    while row > 0 && at - row < MAX_WRAPPED && wraps(row - 1) {
        row -= 1;
    }
    let (mut text, mut cells) = (String::new(), Vec::new());
    while let Some((line, wraps)) = engine.row(row) {
        for (col, cell) in line.iter().enumerate().filter(|(_, cell)| cell.wide != Wide::Spacer) {
            text.push(if cell.c == '\0' { ' ' } else { cell.c });
            cells.resize(text.len(), (row, col));
        }
        if !wraps || row >= at + MAX_WRAPPED {
            break;
        }
        row += 1;
    }
    (text, cells)
}

fn spans(cells: &[(usize, usize)]) -> Cells {
    let mut spans = Cells::new();
    for (row, col) in cells {
        match spans.last_mut() {
            Some((last, range)) if last == row => range.end = col + 1,
            _ => spans.push((*row, *col..col + 1)),
        }
    }
    spans
}

/// The link at a cell, as written. A link the program marked itself wins over one we recognise.
fn at(engine: &Engine, row: usize, column: usize) -> Vec<(links::Kind, String, Cells)> {
    if let Some(uri) = engine.link(row, column) {
        let same = |col: &usize| engine.link(row, *col).as_ref() == Some(&uri);
        let start = (0..=column).rev().take_while(same).last().unwrap_or(column);
        let end = (column..engine.size().cols).take_while(same).last().unwrap_or(start);
        let file = uri.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
        let kind = if file { links::Kind::Path } else { links::Kind::Url };
        return vec![(kind, uri, vec![(row, start..end + 1)])];
    }
    let (text, cells) = joined(engine, row);
    let under = |link: &links::Link| cells[link.range.clone()].contains(&(row, column));
    let found = links::find(&text).into_iter().filter(under);
    found.map(|link| (link.kind, link.text, spans(&cells[link.range]))).collect()
}

/// Marks the link under a point of the pane. Paths count only once the server has found them.
pub fn update(app: &mut App, key: &Key, point: Option<(f32, f32)>) {
    let Some(session) = session::get(app, key) else { return };
    let found = point.map(|(x, y)| {
        let engine = session.shared.engine.lock();
        let (column, row) = session.pane.cell_at(x, y, engine.size());
        at(&engine, engine.row_at(row), column)
    });
    let mut link = None;
    let mut unknown = Vec::new();
    for (kind, text, cells) in found.into_iter().flatten() {
        if kind == links::Kind::Url {
            link = Some((cells, Target::Url(text)));
            break;
        }
        let cwd = state::folder(app, key).unwrap_or_default();
        let (path, line) = links::resolve(&text, &cwd);
        let place = (key.thread.environment.clone(), path.clone());
        let checked = app.get::<Terminals>().files.get(&place);
        if checked.is_none_or(|checked| checked.asked.elapsed() > FRESH) {
            unknown.push(path.clone());
        }
        if let Some(folder) = checked.and_then(|checked| checked.folder) {
            let target = Target::File { path, line: if folder { None } else { line } };
            link = Some((cells, target));
            break;
        }
    }
    if let Some(session) = session::get_mut(app, key) {
        session.pane.over = point;
        session.pane.link = link;
    }
    if !unknown.is_empty() {
        check(app, key, unknown);
    }
}

fn check(app: &mut App, key: &Key, paths: Vec<String>) {
    let environment = key.thread.environment.clone();
    let files = &mut app.get_mut::<Terminals>().files;
    files.retain(|_, checked| checked.asked.elapsed() < FRESH);
    for path in &paths {
        let checked = Checked { asked: Instant::now(), folder: None };
        files.insert((environment.clone(), path.clone()), checked);
    }
    let key = key.clone();
    let payload = json!({ "paths": paths });
    app.call(
        &key.thread.environment.clone(),
        "filesystem.getMetadata",
        payload,
        move |app, _, result| {
            let Ok(result) = result else { return };
            let entries = result.get("entries").and_then(Value::as_array);
            for (path, entry) in paths.into_iter().zip(entries.into_iter().flatten()) {
                let folder = match entry.get("kind").and_then(Value::as_str) {
                    Some("directory") => Some(true),
                    Some("file") => Some(false),
                    _ => None,
                };
                let checked = Checked { asked: Instant::now(), folder };
                app.get_mut::<Terminals>().files.insert((environment.clone(), path), checked);
            }
            if let Some(over) = session::get(app, &key).and_then(|session| session.pane.over) {
                update(app, &key, Some(over));
            }
        },
    );
}

pub fn open(app: &mut App, tx: &mut Tx, key: &Key, target: Target) {
    let panel = match target {
        Target::Url(url) => {
            // Marked links can use other schemes, even though plain text links are always web URLs.
            let web = url.split_once("://").is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            });
            if !web || settings(app).browser_link_target != BrowserLinkTarget::App {
                return open_link(app, tx, &key.thread.environment, &url);
            }
            Panel::Browser { url: Some(url) }
        }
        Target::File { path, line } => {
            // The file panel names files from the thread's folder.
            let folder = session::cwd(app, &key.thread).unwrap_or_default();
            let inside = path.strip_prefix(folder.trim_end_matches('/'));
            let inside = inside.and_then(|rest| rest.strip_prefix('/')).map(str::to_owned);
            Panel::File { path: inside.unwrap_or(path), line }
        }
    };
    app.emit(tx, OpenPanel { thread: key.thread.clone(), panel });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator::{Size, tests::engine};

    #[test]
    fn a_wrapped_link_is_one_link() {
        let mut engine = engine();
        engine.fit(Size { cols: 20, rows: 5 }, (8, 16));
        engine.advance("see 漢 https://example.com/a/long/path ok\r\n".as_bytes());
        let found = at(&engine, 1, 3);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, "https://example.com/a/long/path");
        assert_eq!(found[0].2, vec![(0, 7..20), (1, 0..18)]);
        assert!(at(&engine, 0, 1).is_empty());

        engine.advance(b"\x1b]8;;https://t3.gg\x1b\\docs\x1b]8;;\x1b\\");
        let found = at(&engine, 3, 2);
        assert_eq!(found[0].1, "https://t3.gg");
        assert_eq!(found[0].2, vec![(3, 0..4)]);
    }
}
