//! Pictures of people and projects, and of the image files in a project. They load away from the
//! window, are kept small in memory and on disk, and fade in over what stands in for them.
//!
//! Drawing one asks for it. A row inside `rune::memo` needs [`revision`] in its version, or it
//! keeps the initials after the picture has arrived.

mod files;

mod icon_data;
pub mod icon_picker;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use rune::{AppHandle, El, Image, ImageCache, Pixels, SurfaceFit, Tx, el, row};
use serde_json::json;
use t3_core::intent::Connected;
use t3_core::{App, EnvironmentId};
use t3_store::{Project, ProjectIcon};
use t3_ui::ProjectMark;

use files::{Job, Loaded};

const WORKERS: usize = 4;
/// Pictures kept before the settled ones are forgotten. Their files stay on disk.
const KEPT: usize = 500;
/// How the server names the icon of a project that has none.
const NO_ICON: &str = "project-favicon-missing";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Source {
    /// A person's picture, by its address.
    Person(String),
    /// The icon found in a project's folder, or the file picked for it.
    Project { environment: EnvironmentId, root: String, path: Option<String> },
    /// An image file in a project's folder. Not kept on disk.
    File { environment: EnvironmentId, root: String, path: String },
}

#[derive(Default)]
struct Entry {
    picture: Option<Image>,
    /// Which version of the picture this is, for the ones that can change.
    version: u64,
    /// There is an answer: the picture, or that there is none.
    settled: bool,
}

struct Images {
    /// Makes the smaller copies of each picture. Drawn straight from the large one, a small icon
    /// has jagged edges.
    cache: ImageCache,
    handle: Option<AppHandle<App>>,
    entries: RefCell<HashMap<Source, Entry>>,
    jobs: RefCell<Option<Sender<Job>>>,
    revision: Cell<u64>,
}

impl Images {
    fn send(&self, job: Job) {
        let Some(handle) = &self.handle else { return };
        let mut jobs = self.jobs.borrow_mut();
        let jobs = jobs.get_or_insert_with(|| {
            let (jobs, queue) = channel::<Job>();
            let queue = Arc::new(Mutex::new(queue));
            for _ in 0..WORKERS {
                let (queue, handle) = (queue.clone(), handle.clone());
                std::thread::spawn(move || {
                    loop {
                        let job = queue.lock().ok().and_then(|queue| queue.recv().ok());
                        let Some(job) = job else { return };
                        files::run(&handle, job);
                    }
                });
            }
            jobs
        });
        let _ = jobs.send(job);
    }

    /// The picture, and whether there is still one to wait for. Asks for it the first time.
    fn get(&self, source: Source) -> (Option<Pixels>, bool) {
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.get(&source) {
            return (entry.picture.as_ref().map(|it| it.pixels().clone()), !entry.settled);
        }
        if entries.len() >= KEPT {
            entries.retain(|_, entry| !entry.settled);
        }
        entries.insert(source.clone(), Entry::default());
        self.send(Job::Open(source));
        (None, true)
    }
}

/// Safe to call more than once.
pub fn register(app: &mut App) {
    if app.try_get::<Images>().is_some() {
        return;
    }
    let wake = app.handle.clone();
    let wake = move || {
        if let Some(handle) = &wake {
            handle.update(|_: &mut App, tx: &mut Tx| tx.instant());
        }
    };
    app.insert(Images {
        cache: ImageCache::new(Arc::new(wake)),
        handle: app.handle.clone(),
        entries: RefCell::default(),
        jobs: RefCell::default(),
        revision: Cell::new(0),
    });
    app.on::<Connected>(|app, _, Connected(id)| {
        let images = app.get::<Images>();
        let mut entries = images.entries.borrow_mut();
        // What could not be read before may be there now, and icons may have changed.
        // Files are asked for again when they are next drawn.
        entries.retain(|source, entry| {
            !matches!(source, Source::File { .. }) && (!entry.settled || entry.picture.is_some())
        });
        let here = |source: &&Source| {
            matches!(source, Source::Project { environment, .. } if environment == id)
        };
        let again: Vec<Source> = entries.keys().filter(here).cloned().collect();
        drop(entries);
        images.revision.set(images.revision.get() + 1);
        for source in again {
            find(app, source);
        }
    });
}

/// Changes whenever a picture arrives.
pub fn revision(app: &App) -> u64 {
    app.try_get::<Images>().map_or(0, |images| images.revision.get())
}

/// A person's picture, or the first letter of their name.
pub fn person(app: &App, name: &str, address: Option<&str>, size: f32) -> El {
    let address = address.filter(|address| address.starts_with("http"));
    let picture = address
        .zip(app.try_get::<Images>())
        .and_then(|(address, images)| images.get(Source::Person(address.to_owned())).0);
    fading(size, picture.is_some(), t3_ui::avatar(app, name, picture.as_ref(), size))
}

/// A project's icon: the one picked for it, else the one in its folder, else its initials.
pub fn project(app: &App, environment: &EnvironmentId, project: &Project, size: f32) -> El {
    group(app, &project.title, [(environment, project)], size)
}

/// The icon of several checkouts of one project: the first that has one, else `title`'s initials.
pub fn group<'a>(
    app: &App,
    title: &str,
    projects: impl IntoIterator<Item = (&'a EnvironmentId, &'a Project)>,
    size: f32,
) -> El {
    let mark = projects.into_iter().find_map(|(environment, project)| {
        match look(app, environment, project) {
            (None, true) => Some(None),
            (mark, _) => mark.map(Some),
        }
    });
    let mark = mark.flatten();
    let is_picture = matches!(mark, Some(ProjectMark::Favicon(_)));
    fading(size, is_picture, t3_ui::project_icon(app, title, mark.as_ref(), size))
}

/// An image file in a project's folder, or `fallback` while there is no picture of it.
pub fn file(
    app: &App,
    environment: &EnvironmentId,
    root: &str,
    path: &str,
    size: f32,
    fallback: El,
) -> El {
    let source = Source::File {
        environment: environment.clone(),
        root: root.to_owned(),
        path: path.to_owned(),
    };
    let picture = app.try_get::<Images>().and_then(|images| images.get(source).0);
    let face = match &picture {
        Some(picture) => {
            el().size(size, size).radius(size * 0.125).pixels_fit(picture, SurfaceFit::Fit)
        }
        None => row().size(size, size).center().child(fallback),
    };
    fading(size, picture.is_some(), face)
}

/// The mark, and whether a picture may still come.
fn look(app: &App, environment: &EnvironmentId, project: &Project) -> (Option<ProjectMark>, bool) {
    if let Some(mark) = project.project_icon.as_ref().and_then(picked) {
        return (Some(mark), false);
    }
    let Some(images) = app.try_get::<Images>() else { return (None, false) };
    let (picture, waits) = images.get(Source::Project {
        environment: environment.clone(),
        root: project.workspace_root.clone(),
        path: project.favicon_path.clone().filter(|path| !path.is_empty()),
    });
    (picture.map(ProjectMark::Favicon), waits)
}

fn picked(icon: &ProjectIcon) -> Option<ProjectMark> {
    let color = icon.color.as_deref().map(str::to_owned);
    match &*icon.kind {
        "emoji" => icon.emoji.clone().map(ProjectMark::Emoji),
        "lucide" => icon.name.clone().map(|name| ProjectMark::Icon { name, color }),
        "monogram" => icon.text.clone().map(|text| ProjectMark::Monogram { text, color }),
        _ => None,
    }
}

/// The picture fades in as the initials fade out, without moving anything.
fn fading(size: f32, is_picture: bool, face: El) -> El {
    let key = if is_picture { "picture" } else { "initials" };
    el().size(size, size).child(face.absolute(0.0, 0.0).key(key))
}

/// Asks the project's server where the picture is now, and reads it when it is another one.
fn find(app: &App, source: Source) {
    let (environment, resource) = match &source {
        Source::Person(_) => return,
        Source::Project { environment, root, path } => {
            let mut resource = json!({ "_tag": "project-favicon", "cwd": root });
            if let Some(path) = path {
                resource["path"] = json!(path);
            }
            (environment, resource)
        }
        Source::File { environment, root, path } => {
            // As a download, since the server has no preview of an .icns file.
            let resource = json!({
                "_tag": "draft-workspace-file",
                "cwd": root,
                "path": path,
                "disposition": "attachment",
            });
            (environment, resource)
        }
    };
    let Some(base) = app.environments.get(environment).map(|it| it.http_base.clone()) else {
        return;
    };
    let environment = environment.clone();
    app.call(&environment, "assets.createUrl", json!({ "resource": resource }), {
        move |app, tx, answer| {
            let address = answer.as_ref().ok().and_then(|it| it["relativeUrl"].as_str());
            // An unreachable server says nothing about the icon already here.
            let Some(address) = address else { return settle(app, tx, &source, None) };
            let name = last_part(address);
            if name == NO_ICON {
                return forget(app, tx, &source);
            }
            let version = files::hash(name);
            let images = app.get::<Images>();
            let entry = images.entries.borrow().get(&source).map(|entry| entry.version);
            // A file keeps its address when it changes.
            if entry == Some(version) && !matches!(source, Source::File { .. }) {
                return settle(app, tx, &source, None);
            }
            let address = format!("{}{address}", base.trim_end_matches('/'));
            images.send(Job::Fetch { source, address, version });
        }
    });
}

fn last_part(address: &str) -> &str {
    let path = address.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').next().unwrap_or_default()
}

/// The final answer for `source`. Without a picture, one that is already shown stays.
fn settle(app: &mut App, tx: &mut Tx, source: &Source, loaded: Option<Loaded>) {
    show(app, tx, source, loaded);
    let images = app.get::<Images>();
    if let Some(entry) = images.entries.borrow_mut().get_mut(source) {
        entry.settled = true;
    }
    images.revision.set(images.revision.get() + 1);
}

fn show(app: &mut App, tx: &mut Tx, source: &Source, loaded: Option<Loaded>) {
    let Some(Loaded { width, height, rgba, version }) = loaded else { return };
    let images = app.get::<Images>();
    let mut entries = images.entries.borrow_mut();
    // Forgotten while it was on its way, so it may be out of date. Drawing it asks again.
    let Some(entry) = entries.get_mut(source) else { return };
    entry.picture = Some(images.cache.rgba(width, height, rgba));
    entry.version = version;
    images.revision.set(images.revision.get() + 1);
    tx.animated();
}

/// The project has no icon any more.
fn forget(app: &mut App, tx: &mut Tx, source: &Source) {
    let images = app.get::<Images>();
    let entry = Entry { settled: true, ..Entry::default() };
    let before = images.entries.borrow_mut().insert(source.clone(), entry);
    images.revision.set(images.revision.get() + 1);
    if before.is_some_and(|entry| entry.picture.is_some()) {
        images.send(Job::Remove(source.clone()));
        tx.animated();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_is_named_by_the_last_part_of_its_address() {
        assert_eq!(last_part("/api/assets/abc/v1-9f-logo.svg?x=/1"), "v1-9f-logo.svg");
        assert_eq!(last_part("/api/assets/abc/project-favicon-missing"), NO_ICON);
    }
}
