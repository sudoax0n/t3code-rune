//! What the copy shortcut refers to while the panel is open.

use crate::{Surface, current, tabs};
use t3_core::intent::Panel;
use t3_core::{App, Route, ThreadRef};

#[derive(Debug, PartialEq)]
pub enum Reference {
    Thread(ThreadRef),
    PullRequest(String),
    Issue(String),
    Browser(String),
    File(String),
    Folder(String),
    Commit(String),
}

pub fn active_reference(app: &App) -> Option<Reference> {
    match app.route {
        Route::Page(t3_pr_list::PAGE) => {
            return Some(Reference::PullRequest(t3_pr_list::selected_url(app)?.trim().to_owned()));
        }
        Route::Page("issues") => {
            return match t3_issues::selected_panel(app)? {
                Panel::PullRequest { url, .. } => {
                    Some(Reference::PullRequest(url.trim().to_owned()))
                }
                Panel::Issue { url, .. } => Some(Reference::Issue(url.trim().to_owned())),
                _ => None,
            };
        }
        Route::Home | Route::Thread(_) => {}
        _ => return None,
    }
    let owner = current(app)?;
    let surface = tabs(app, &owner).filter(|tabs| tabs.open)?.active()?;
    let source = surface.source().unwrap_or(owner);
    let surface = match surface {
        Surface::FromChat { surface, .. } => surface.as_ref(),
        other => other,
    };
    let root = || t3_branch::project_folder(app, &source).map(|(_, path)| path);
    let file = |path: &str| Reference::File(clipboard_path(path, root().unwrap_or_default()));
    Some(match surface {
        Surface::PullRequest { url, .. } => Reference::PullRequest(url.trim().to_owned()),
        Surface::Issue { url, .. } => Reference::Issue(url.trim().to_owned()),
        Surface::Thread { .. } => Reference::Thread(surface.child()?),
        Surface::Browser => {
            let url = t3_preview::active_url(app, &source)?.trim();
            if url.is_empty() {
                return None;
            }
            Reference::Browser(url.to_owned())
        }
        Surface::File { path } if !path.trim().is_empty() => file(path),
        Surface::Files => {
            let path = root().filter(|path| !path.is_empty())?;
            Reference::Folder(clipboard_path(path, path))
        }
        Surface::Diff => match t3_diff::selection(app, &source)? {
            t3_diff::Selection::Commit(sha) => Reference::Commit(sha.to_owned()),
            t3_diff::Selection::File(path) => file(path),
        },
        _ => return None,
    })
}

fn clipboard_path(path: &str, root: &str) -> String {
    let windows = |s: &str| match s.as_bytes() {
        [b'\\', b'\\', ..] => true,
        [drive, b':', b'/' | b'\\', ..] | [drive, b':'] => drive.is_ascii_alphabetic(),
        _ => false,
    };
    if windows(path) || (!path.starts_with('/') && windows(root)) {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RightPanel, Tabs, storage_key};

    #[test]
    fn paths_follow_the_file_host() {
        assert_eq!(clipboard_path("a:b/src/main.rs", "/project"), "a:b/src/main.rs");
        assert_eq!(clipboard_path("src/main.rs", "D:/project"), r"src\main.rs");
        assert_eq!(clipboard_path("src/main.rs", r"\\host\share"), r"src\main.rs");
        assert_eq!(clipboard_path("/tmp/file", "D:/project"), "/tmp/file");
    }

    #[test]
    fn follows_the_visible_tab_only() {
        let mut app = App::default();
        let owner = ThreadRef { environment: "local".into(), thread: "main".into() };
        app.route = Route::Thread(owner.clone());
        let mut tabs = Tabs::default();
        tabs.show(Surface::Issue {
            environment: "remote".into(),
            url: "https://example.org/1".into(),
        });
        tabs.show(Surface::File { path: "src/main.rs".into() });
        let key = storage_key(&owner);
        app.insert(RightPanel {
            threads: [(key.clone(), tabs)].into(),
            picking: Default::default(),
        });
        assert_eq!(active_reference(&app), Some(Reference::File("src/main.rs".into())));
        let tabs = app.get_mut::<RightPanel>().threads.get_mut(&key).unwrap();
        tabs.close(|id| id.starts_with("file:"));
        assert_eq!(active_reference(&app), Some(Reference::Issue("https://example.org/1".into())));
        app.get_mut::<RightPanel>().threads.get_mut(&key).unwrap().hide();
        assert_eq!(active_reference(&app), None);
    }
}
