//! Every open file, kept while its tab is hidden so that drafts, undo and the place in it survive.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rune::{Image, ImageCache, ImageLimits, TextEdit, Tx};
use rune_kit::{CodeLayoutHandle, ImageZoom};
use t3_core::intent::AttachedFile;
use t3_core::{App, EnvironmentId, ThreadRef};
use t3_files::open_in::Target;
use t3_store::{Item, ItemBody, Store};

use crate::archive::{Archive, Row};
use crate::asset::Grants;
use crate::find::Find;
use crate::kind::{self, Kind};
use crate::large::LargeText;
use crate::media::Media;
use crate::save::Saves;
use crate::selection::Commenting;
use crate::sqlite::{Rows, Table};

/// Files kept once nothing shows them. Drafts are kept whatever this says.
const KEPT: usize = 12;
const IDLE_BYTES: usize = 48 << 20;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileKey {
    pub environment: EnvironmentId,
    pub cwd: Arc<str>,
    /// Relative to `cwd`, or absolute for a file outside it.
    pub path: Arc<str>,
    /// Set for a file on a message. Its path is only a name, and it is in no folder.
    pub attachment: Option<Arc<AttachedFile>>,
}

impl FileKey {
    pub fn absolute(&self) -> String {
        kind::absolute(&self.cwd, &self.path)
    }

    /// The file for an editor, at the line that is marked in it.
    pub fn target(&self, file: Option<&OpenFile>) -> Target {
        let line = file.and_then(OpenFile::marked_lines).map(|(line, _)| line);
        Target::file(&self.environment, self.absolute(), line)
    }

    /// Whether it is outside the project.
    pub fn is_host(&self) -> bool {
        self.attachment.is_some() || kind::is_host_path(&self.path)
    }

    /// The start of every element key in this file's panel. Rune reads a slash as a step into an
    /// element, so there are none.
    pub fn id(&self) -> String {
        match &self.attachment {
            Some(file) => format!("attachment:{}:{}", self.environment, file.id).replace('/', "|"),
            None => {
                format!("file:{}:{}:{}", self.environment, self.cwd, self.path).replace('/', "|")
            }
        }
    }

    pub fn name(&self) -> &str {
        let Some(file) = &self.attachment else { return kind::file_name(&self.path) };
        // A name supplied by another machine must stay inside the download folder.
        let name = kind::file_name(&file.name);
        match name {
            "" | "." | ".." => "file",
            _ if name.contains(':') => "file",
            _ => name,
        }
    }
}

/// Names a file the way the project knows it. None until the thread's project has loaded.
pub fn locate(app: &App, thread: &ThreadRef, path: &str) -> Option<FileKey> {
    let (_, cwd) = t3_branch::project_folder(app, thread)?;
    Some(FileKey {
        environment: thread.environment.clone(),
        cwd: cwd.into(),
        path: kind::workspace_path(cwd, path).into(),
        attachment: None,
    })
}

pub struct OpenFile {
    /// The thread it was last opened from, which file addresses are signed for.
    pub thread: ThreadRef,
    pub kind: Kind,
    pub content: Content,
    pub loading: bool,
    /// The agent may have changed the file since it was read.
    pub stale: bool,
    /// The agent's work at the last read, to notice when there is more.
    pub seen: Option<String>,
    /// Tells the newest request's answer from an older one's.
    pub request: u64,
    /// The person chose to load it whatever its size.
    pub any_size: bool,
    /// The file's version, for contents that arrive by address.
    pub revision: Option<String>,
    /// Overrides the wrapping setting for this file.
    pub wrap: Option<bool>,
    /// Line to bring into view, counted from 1.
    pub reveal: Option<u32>,
    /// The revealed line stays marked until the text is clicked or edited.
    pub marked: Option<u32>,
    /// A revealed line shows the source whatever the saved view is.
    pub source: bool,
    pub saving_copy: bool,
    /// Being added to the next message.
    pub adding: bool,
    used: Cell<u64>,
}

pub enum Content {
    ProjectFolder(Arc<str>),
    HostFolder { root: Arc<str>, list: crate::header::HostFolder },
    Loading,
    Failed(Failed),
    Text(Box<TextFile>),
    Large(LargeText),
    Document(Arc<[u8]>),
    Image { image: Image, zoom: ImageZoom },
    Media(Box<Media>),
    Font(Vec<String>),
    Archive(Box<ArchiveView>),
    Database(Box<Database>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failed {
    pub message: String,
    pub reason: Option<String>,
    /// Shown for paths that could not be read.
    pub attempted: Option<String>,
    pub folder: Option<String>,
    pub size: Option<u64>,
    pub too_large: bool,
    /// Nothing will change by asking again.
    pub fixed: bool,
}

pub struct TextFile {
    pub edit: TextEdit,
    /// The text on disk with its own line endings, as last read or written.
    pub loaded: String,
    pub bytes: u64,
    /// Only the start of the file is here.
    pub truncated: bool,
    pub read_only: bool,
    pub saves: Saves,
    pub timer: bool,
    pub layout: CodeLayoutHandle,
    pub commenting: Option<Commenting>,
    pub comments: crate::comments::Comments,
    /// Counts selection changes, so the buttons wait for the last one.
    pub moves: u64,
    /// The text as the table view reads it, made when that view opens.
    pub table: Option<Arc<[u8]>>,
    /// Inert text for platforms without sandboxed web views and for failed page loads.
    pub page: Option<t3_documents::Html>,
}

pub struct ArchiveView {
    pub archive: Archive,
    pub bytes: u64,
    /// Empty, or ends in a slash.
    pub folder: String,
    pub rows: Vec<Row>,
    pub member: Option<Member>,
    pub password: TextEdit,
    pub unlocked: Option<String>,
}

pub struct Member {
    pub entry: usize,
    pub path: String,
    pub content: MemberContent,
}

pub enum MemberContent {
    Loading,
    /// Holds whether the last one was wrong.
    Password(bool),
    Failed(String),
    Text {
        edit: Box<TextEdit>,
        truncated: bool,
    },
    Image {
        image: Image,
        zoom: Box<ImageZoom>,
    },
}

pub struct Database {
    pub bytes: Arc<[u8]>,
    pub tables: Vec<Table>,
    pub table: usize,
    pub page: u64,
    pub rows: Option<Rows>,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Files {
    pub quit_deadline: Option<std::time::Instant>,
    pub open: HashMap<FileKey, OpenFile>,
    pub grants: HashMap<EnvironmentId, Grants>,
    pub asking_grants: HashSet<EnvironmentId>,
    pub find: Find,
    pub folders: crate::header::Folders,
    pub explorer: crate::explorer::Explorer,
    pub spare_zoom: ImageZoom,
    images: Option<Arc<ImageCache>>,
    // The same path can be visible in several windows before its first read finishes.
    pub mounted: HashMap<FileKey, usize>,
    /// Files the view asked for this frame, so that each is opened once.
    asked: RefCell<HashSet<FileKey>>,
    clock: Cell<u64>,
}

impl Files {
    pub fn file(&self, key: &FileKey) -> Option<&OpenFile> {
        self.open.get(key)
    }

    pub fn file_mut(&mut self, key: &FileKey) -> Option<&mut OpenFile> {
        self.open.get_mut(key)
    }

    pub fn text(&self, key: &FileKey) -> Option<&TextFile> {
        match &self.open.get(key)?.content {
            Content::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn text_mut(&mut self, key: &FileKey) -> Option<&mut TextFile> {
        match &mut self.open.get_mut(key)?.content {
            Content::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn archive_mut(&mut self, key: &FileKey) -> Option<&mut ArchiveView> {
        match &mut self.open.get_mut(key)?.content {
            Content::Archive(view) => Some(view),
            _ => None,
        }
    }

    pub fn database_mut(&mut self, key: &FileKey) -> Option<&mut Database> {
        match &mut self.open.get_mut(key)?.content {
            Content::Database(view) => Some(view),
            _ => None,
        }
    }

    pub fn media_mut(&mut self, key: &FileKey) -> Option<&mut Media> {
        match &mut self.open.get_mut(key)?.content {
            Content::Media(media) => Some(media),
            _ => None,
        }
    }

    /// Whether this connection may read the file. None until the server has said.
    pub fn may_read(&self, key: &FileKey) -> Option<bool> {
        // Whoever may read a message may read what is attached to it.
        if key.attachment.is_some() {
            return Some(true);
        }
        self.grants.get(&key.environment).map(|grants| grants.read)
    }

    pub fn can_write(&self, key: &FileKey) -> bool {
        !key.is_host() && self.grants.get(&key.environment).is_some_and(|it| it.write)
    }

    /// Notes that a view shows this file, and whether it is the first time since it was asked for.
    pub fn touch(&self, key: &FileKey) -> bool {
        self.clock.set(self.clock.get() + 1);
        if let Some(file) = self.open.get(key) {
            file.used.set(self.clock.get());
        }
        let due = self.open.get(key).is_none_or(|file| {
            file.stale
                && !file.loading
                && !file.has_draft()
                && (!file.writing_comment() || self.may_read(key).is_none())
        });
        due && self.asked.borrow_mut().insert(key.clone())
    }

    pub fn answered(&self, key: &FileKey) {
        self.asked.borrow_mut().remove(key);
    }

    pub fn unmount(app: &mut App, key: &FileKey) {
        let files = app.get_mut::<Files>();
        if let Some(views) = files.mounted.get_mut(key) {
            *views -= 1;
            if *views == 0 {
                files.mounted.remove(key);
                Self::make_room(app);
            }
        }
    }

    /// Keep recent previews without letting a few large logs fill the cache.
    pub fn make_room(app: &mut App) {
        let files = app.get::<Files>();
        let mut idle: Vec<_> = files
            .open
            .iter()
            .filter(|(key, file)| {
                !files.mounted.contains_key(*key)
                    && !file.has_draft()
                    && !file.writing_comment()
                    && !file.loading
                    && !file.saving_copy
                    && !matches!(&file.content, Content::Text(text) if text.comments.entries.iter().any(|note| {
                        t3_composer::notes::pending(app, &note.thread, &note.id)
                    }))
            })
            .map(|(key, file)| (file.used.get(), key.clone(), file.content.cache_bytes()))
            .collect();
        idle.sort_unstable_by_key(|(used, ..)| std::cmp::Reverse(*used));
        let mut room = IDLE_BYTES;
        let mut slots = KEPT;
        let files = app.get_mut::<Files>();
        for (_, key, bytes) in idle {
            if slots > 0 && bytes <= room {
                slots -= 1;
                room -= bytes;
            } else {
                files.open.remove(&key);
            }
        }
    }

    pub fn images(&mut self, app_waker: impl FnOnce() -> rune::Waker) -> Arc<ImageCache> {
        self.images
            .get_or_insert_with(|| {
                let limits = ImageLimits::new().with_stream_animations_over(4 << 20);
                Arc::new(ImageCache::new(app_waker()).with_default_limits(limits))
            })
            .clone()
    }
}

impl Content {
    // Count the main buffers. Undo state and native decoder allocations are outside this estimate.
    fn cache_bytes(&self) -> usize {
        match self {
            Self::Large(file) => file.text.len() + file.lines() * size_of::<u32>(),
            Self::Document(bytes) => bytes.len(),
            Self::Database(db) => db.bytes.len(),
            Self::Archive(view) => view.bytes as usize,
            Self::Image { image, .. } => image.decoded_bytes(),
            Self::Text(file) => {
                file.loaded.capacity()
                    + file.edit.text.len()
                    + file.comments.cache_bytes()
                    + file.table.as_ref().map_or(0, |table| table.len())
            }
            _ => 0,
        }
    }
}

impl OpenFile {
    pub fn new(thread: ThreadRef, kind: Kind) -> Self {
        Self {
            thread,
            kind,
            content: Content::Loading,
            loading: false,
            stale: false,
            seen: None,
            request: 0,
            any_size: false,
            revision: None,
            wrap: None,
            reveal: None,
            marked: None,
            source: false,
            saving_copy: false,
            adding: false,
            used: Cell::new(u64::MAX),
        }
    }

    /// The lines that stand out: the one the file was opened at, or those being commented on.
    pub fn marked_lines(&self) -> Option<(u32, u32)> {
        let marked = self.marked.or(self.reveal).map(|line| (line, line));
        marked.or_else(|| match &self.content {
            Content::Text(text) => Some(text.commenting.as_ref()?.lines),
            _ => None,
        })
    }

    /// Reads it again when it next shows. An attachment never changes, so once is enough.
    pub fn outdate(&mut self, key: &FileKey) {
        self.stale |= key.attachment.is_none()
            || matches!(self.content, Content::Loading | Content::Failed(_));
    }

    pub fn writing_comment(&self) -> bool {
        matches!(&self.content, Content::Text(text) if text.commenting.as_ref().is_some_and(|form| form.draft.is_some()))
    }

    pub fn has_draft(&self) -> bool {
        matches!(&self.content, Content::Text(text) if text.saves.is_pending())
    }
}

/// Redraws the window from any thread.
pub fn waker(app: &App) -> rune::Waker {
    let handle = app.handle.clone();
    Arc::new(move || {
        if let Some(handle) = &handle {
            handle.update(|_: &mut App, _: &mut Tx| {});
        }
    })
}

/// Names how far the agent's work on files has come. When it changes, files are worth reading
/// again.
pub fn work_seen(app: &App, thread: &ThreadRef) -> Option<String> {
    let detail = app.try_get::<Store>()?.detail(thread)?;
    let mut running = 0;
    let touches = |item: &&Arc<Item>| {
        matches!(
            item.body,
            ItemBody::CommandExecution(_)
                | ItemBody::FileChange(_)
                | ItemBody::DynamicTool(_)
                | ItemBody::Subagent(_)
        )
    };
    let settled = detail.items().rev().filter(touches).find(|item| {
        running += usize::from(!item.status.is_terminal());
        item.status.is_terminal()
    });
    let settled = settled.map(|item| item.id.to_string()).unwrap_or_default();
    Some(format!("{settled}:{running}:{}", detail.checkpoints.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_to_an_edited_file_defers_refresh_until_the_draft_is_resolved() {
        let mut app = App::default();
        let thread = ThreadRef { environment: "local".into(), thread: "chat".into() };
        let key = FileKey {
            environment: thread.environment.clone(),
            cwd: "/work".into(),
            path: "notes".into(),
            attachment: None,
        };
        let mut file = OpenFile::new(thread, Kind::Text);
        file.content = Content::Text(Box::new(TextFile::new("draft".into(), 5)));
        file.loading = true;
        let mut files = Files::default();
        files.open.insert(key.clone(), file);
        app.insert(files);
        crate::write::edited(&mut app, &mut Tx::default(), &key);
        let files = app.get_mut::<Files>();
        let file = files.file_mut(&key).unwrap();
        assert!(!file.loading && file.request > 0);
        file.stale = true;
        assert!(!files.touch(&key));
        files.text_mut(&key).unwrap().saves.discard();
        assert!(files.touch(&key));
    }

    #[test]
    fn oversized_previews_leave_after_the_last_view_but_drafts_stay() {
        let mut files = Files::default();
        let thread = ThreadRef { environment: "local".into(), thread: "chat".into() };
        let key = FileKey {
            environment: thread.environment.clone(),
            cwd: "/".into(),
            path: "log".into(),
            attachment: None,
        };
        let mut file = OpenFile::new(thread, Kind::Text);
        // Reserve the capacity without writing a large fixture.
        let text = TextFile::new(String::with_capacity(IDLE_BYTES + 1), 0);
        file.content = Content::Text(Box::new(text));
        files.open.insert(key.clone(), file);
        files.mounted.insert(key.clone(), 2);
        let mut app = App::default();
        app.insert(files);
        Files::unmount(&mut app, &key);
        assert!(app.get::<Files>().file(&key).is_some());
        Files::unmount(&mut app, &key);
        assert!(app.get::<Files>().file(&key).is_none());

        let thread = ThreadRef { environment: key.environment.clone(), thread: "chat".into() };
        let mut draft = OpenFile::new(thread, Kind::Text);
        let mut text = TextFile::new(String::with_capacity(IDLE_BYTES + 1), 0);
        text.saves.edited(std::time::Instant::now(), String::new);
        draft.content = Content::Text(Box::new(text));
        app.get_mut::<Files>().open.insert(key.clone(), draft);
        Files::make_room(&mut app);
        assert!(app.get::<Files>().file(&key).unwrap().has_draft());
    }
}
