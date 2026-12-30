//! The tabs of each thread and what can be done to them, apart from any drawing.

use serde::{Deserialize, Serialize};
use t3_core::ThreadRef;
use t3_core::intent::Panel;

/// What one tab shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Surface {
    Diff,
    Files,
    File {
        path: String,
    },
    /// A file on a message.
    Attachment {
        id: String,
        name: String,
        mime_type: String,
        size: u64,
    },
    Browser,
    /// The picker, also the device tab saved by older versions.
    Device,
    DeviceTab {
        target: t3_device::Target,
        title: Option<String>,
    },
    Terminal,
    LinkedItems,
    WorkflowRun {
        environment: String,
        run: String,
    },
    Subagents,
    Thread {
        environment: String,
        thread: String,
    },
    /// The tab is in the main panel, but its content belongs to this conversation.
    FromChat {
        environment: String,
        thread: String,
        surface: Box<Surface>,
    },
    PullRequest {
        environment: String,
        url: String,
    },
    Issue {
        environment: String,
        url: String,
    },
}

impl Surface {
    pub fn thread(thread: &ThreadRef) -> Self {
        Surface::Thread {
            environment: thread.environment.to_string(),
            thread: thread.thread.to_string(),
        }
    }

    pub fn in_chat(self, source: &ThreadRef) -> Self {
        match self {
            Self::File { .. }
            | Self::Attachment { .. }
            | Self::Files
            | Self::Diff
            | Self::Browser
            | Self::Device
            | Self::DeviceTab { .. }
            | Self::Terminal => Self::FromChat {
                environment: source.environment.to_string(),
                thread: source.thread.to_string(),
                surface: Box::new(self),
            },
            _ => self,
        }
    }

    pub fn source(&self) -> Option<ThreadRef> {
        let Self::FromChat { environment, thread, .. } = self else { return None };
        Some(ThreadRef { environment: environment.as_str().into(), thread: thread.as_str().into() })
    }

    /// The thread's own browser, or that of a chat beside it.
    pub fn is_browser(&self) -> bool {
        match self {
            Self::Browser => true,
            Self::FromChat { surface, .. } => surface.is_browser(),
            _ => false,
        }
    }

    pub fn device(&self) -> Option<&t3_device::Target> {
        match self {
            Self::DeviceTab { target, .. } => Some(target),
            Self::FromChat { surface, .. } => surface.device(),
            _ => None,
        }
    }

    fn rename(&mut self, name: Option<String>) {
        match self {
            Self::DeviceTab { title, .. } => *title = name,
            Self::FromChat { surface, .. } => surface.rename(name),
            _ => {}
        }
    }

    pub fn file(&self) -> Option<&str> {
        match self {
            Self::File { path } => Some(path),
            Self::FromChat { surface, .. } => surface.file(),
            _ => None,
        }
    }

    /// Whether it is a tab of this kind, from this conversation or another.
    pub fn shows(&self, kind: &Surface) -> bool {
        match self {
            Self::FromChat { surface, .. } => surface.shows(kind),
            _ => self == kind,
        }
    }

    /// The same for two surfaces that belong in one tab.
    pub fn id(&self) -> String {
        match self {
            Surface::FromChat { environment, thread, surface } => {
                format!("from:{environment}:{thread}:{}", surface.id())
            }
            Surface::Diff => "diff".into(),
            Surface::Files => "files".into(),
            Surface::File { path } => format!("file:{path}"),
            Surface::Attachment { id, .. } => format!("attachment:{id}"),
            Surface::Browser => "browser".into(),
            Surface::Device => "device".into(),
            Surface::DeviceTab { target, .. } => {
                let (host, device) = &target.key;
                // Both identifiers may themselves contain colons.
                format!("device:{}:{host}:{device}", host.len())
            }
            Surface::Terminal => "terminal".into(),
            Surface::WorkflowRun { environment, run } => {
                format!("workflow-run:{environment}:{run}")
            }
            Surface::LinkedItems => "linked-items".into(),
            Surface::Subagents => "subagents".into(),
            Surface::Thread { environment, thread } => format!("thread:{environment}:{thread}"),
            Surface::PullRequest { environment, url } => format!("pull:{environment}:{url}"),
            Surface::Issue { environment, url } => format!("issue:{environment}:{url}"),
        }
    }

    /// The conversation a thread tab shows.
    pub fn child(&self) -> Option<ThreadRef> {
        match self {
            Surface::Thread { environment, thread } => Some(ThreadRef {
                environment: environment.as_str().into(),
                thread: thread.as_str().into(),
            }),
            _ => None,
        }
    }
}

impl From<&Panel> for Surface {
    fn from(panel: &Panel) -> Self {
        match panel {
            Panel::Diff { .. } | Panel::Commit(_) => Surface::Diff,
            Panel::Files => Surface::Files,
            Panel::File { path, .. } => Surface::File { path: path.clone() },
            Panel::Attachment(file) => Surface::Attachment {
                id: file.id.to_string(),
                name: file.name.clone(),
                mime_type: file.mime_type.clone(),
                size: file.size,
            },
            Panel::Browser { .. } => Surface::Browser,
            Panel::Device => Surface::Device,
            Panel::Terminal { .. } => Surface::Terminal,
            Panel::WorkflowRun { environment, run } => {
                Surface::WorkflowRun { environment: environment.to_string(), run: run.to_string() }
            }
            Panel::Subagent(thread) => Surface::thread(thread),
            Panel::PullRequest { environment, url } => Surface::PullRequest {
                environment: environment.to_string(),
                url: t3_pr_detail::base_url(url).to_owned(),
            },
            Panel::Issue { environment, url } => {
                Surface::Issue { environment: environment.to_string(), url: url.clone() }
            }
        }
    }
}

/// One thread's panel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tabs {
    pub open: bool,
    pub maximized: bool,
    pub active: Option<String>,
    pub surfaces: Vec<Surface>,
    pub preview: Option<String>,
    pub device_title: Option<String>,
    #[serde(skip_serializing_if = "crate::proactive::Offers::is_empty")]
    pub offers: crate::proactive::Offers,
}

impl Tabs {
    /// Nothing worth remembering.
    pub fn is_blank(&self) -> bool {
        !self.open && self.surfaces.is_empty() && self.offers.is_empty()
    }

    pub fn active(&self) -> Option<&Surface> {
        self.surface(self.active.as_deref()?)
    }

    pub fn surface(&self, id: &str) -> Option<&Surface> {
        self.surfaces.iter().find(|surface| surface.id() == id)
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.surfaces.iter().position(|surface| surface.id() == id)
    }

    pub fn is_showing(&self, surface: &Surface) -> bool {
        self.open && self.active.as_deref() == Some(&*surface.id())
    }

    pub fn show(&mut self, surface: Surface) {
        let id = surface.id();
        self.keep(&id);
        if self.index(&id).is_none() {
            self.surfaces.push(surface);
        }
        self.active = Some(id);
        self.open = true;
    }

    /// A choice takes the picker's place. Choosing a device twice returns to its
    /// existing tab, keeping its position and the name the person gave it.
    pub fn picked(&mut self, picker: &str, mut device: Surface) {
        let Some(index) = self.index(picker) else { return };
        let id = device.id();
        if picker == id {
            return;
        }
        let title = if picker == "device" { self.device_title.take() } else { None };
        if self.index(&id).is_some() {
            self.surfaces.remove(index);
        } else {
            device.rename(title);
            self.surfaces[index] = device;
        }
        if self.active.as_deref() == Some(picker) {
            self.active = Some(id);
        }
    }

    pub fn rename_device(&mut self, id: &str, title: Option<String>) {
        if id == "device" {
            self.device_title = title;
        } else if let Some(index) = self.index(id) {
            self.surfaces[index].rename(title);
        }
    }

    pub fn preview(&mut self, file: Surface) {
        let id = file.id();
        if self.index(&id).is_none() {
            if let Some(at) = self.preview.as_ref().and_then(|old| self.index(old)) {
                self.surfaces[at] = file;
            } else {
                self.surfaces.push(file);
            }
            self.preview = Some(id.clone());
        }
        self.active = Some(id);
        self.open = true;
    }

    pub fn keep(&mut self, id: &str) {
        if self.preview.as_deref() == Some(id) {
            self.preview = None;
        }
    }

    /// Opens the panel on `surface`, or closes the panel if that is what it shows.
    pub fn toggle_surface(&mut self, surface: Surface) {
        if self.is_showing(&surface) { self.hide() } else { self.show(surface) }
    }

    pub fn activate(&mut self, id: &str) {
        if self.index(id).is_some() {
            self.active = Some(id.to_owned());
        }
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.maximized = false;
    }

    pub fn toggle(&mut self) {
        if self.open { self.hide() } else { self.open = true }
    }

    pub fn toggle_maximized(&mut self) {
        self.maximized = !(self.open && self.maximized);
        self.open = true;
    }

    /// Closes the tabs `closing` says to. The tab after an active one that closes takes its
    /// place, and the panel closes with its last tab.
    pub fn close(&mut self, closing: impl Fn(&str) -> bool) {
        let active = self.active.take();
        let before = active.as_deref().and_then(|id| self.index(id)).unwrap_or(0);
        let kept_before = self.surfaces[..before].iter().filter(|s| !closing(&s.id())).count();
        if self.preview.as_deref().is_some_and(&closing) {
            self.preview = None;
        }
        if closing("device") {
            self.device_title = None;
        }
        self.surfaces.retain(|surface| !closing(&surface.id()));
        let Some(last) = self.surfaces.len().checked_sub(1) else {
            self.hide();
            return;
        };
        self.active = Some(match active {
            Some(id) if !closing(&id) => id,
            _ => self.surfaces[kept_before.min(last)].id(),
        });
    }

    pub fn close_others(&mut self, id: &str) {
        self.close(|other| other != id);
        self.activate(id);
    }

    pub fn close_right_of(&mut self, id: &str) {
        let Some(index) = self.index(id) else { return };
        let right: Vec<String> = self.surfaces[index + 1..].iter().map(Surface::id).collect();
        let hides_active = self.active.as_ref().is_some_and(|active| right.contains(active));
        self.close(|other| right.iter().any(|id| id == other));
        if hides_active {
            self.activate(id);
        }
    }

    /// Moves the tabs of `ids` together to where `target` is, keeping their order.
    pub fn move_to(&mut self, ids: &[String], target: &str) {
        let is_moving = |surface: &Surface| ids.contains(&surface.id());
        let (Some(to), Some(from)) = (self.index(target), self.surfaces.iter().position(is_moving))
        else {
            return;
        };
        if ids.iter().any(|id| id == target) {
            return;
        }
        let (moving, mut rest): (Vec<_>, Vec<_>) =
            self.surfaces.drain(..).partition(|surface| is_moving(surface));
        let at = rest.iter().position(|surface| surface.id() == target).unwrap_or(rest.len());
        let at = if from < to { (at + 1).min(rest.len()) } else { at };
        rest.splice(at..at, moving);
        self.surfaces = rest;
    }

    /// The tabs from the active one to `id`, for a shift click.
    pub fn range_to(&self, id: &str) -> Vec<String> {
        let to = self.index(id).unwrap_or(0);
        let from = self.active.as_deref().and_then(|id| self.index(id)).unwrap_or(to);
        self.surfaces[from.min(to)..=from.max(to)].iter().map(Surface::id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_review_tabs_restore_without_newer_panel_fields() {
        let saved = r#"{
            "open":true,
            "active":"pull:remote:https://github.com/acme/repo/pull/1",
            "surfaces":[{"kind":"pull-request","environment":"remote","url":"https://github.com/acme/repo/pull/1"}]
        }"#;
        let tabs: Tabs = serde_json::from_str(saved).unwrap();
        assert!(tabs.is_showing(&Surface::PullRequest {
            environment: "remote".into(),
            url: "https://github.com/acme/repo/pull/1".into(),
        }));
    }

    fn tabs(active: &str) -> Tabs {
        let file = |path: &str| Surface::File { path: path.into() };
        Tabs {
            open: true,
            maximized: false,
            preview: None,
            device_title: None,
            offers: Default::default(),
            active: Some(active.into()),
            surfaces: vec![Surface::Diff, Surface::Files, file("a"), Surface::Terminal],
        }
    }

    fn order(tabs: &Tabs) -> Vec<String> {
        tabs.surfaces.iter().map(Surface::id).collect()
    }

    #[test]
    fn closing_the_active_tab_shows_its_right_neighbour_then_its_left() {
        let mut tabs = tabs("file:a");
        tabs.close(|id| id == "file:a");
        assert_eq!(tabs.active.as_deref(), Some("terminal"));
        tabs.close(|id| id == "terminal");
        assert_eq!(tabs.active.as_deref(), Some("files"));
        tabs.close(|id| id == "diff");
        assert_eq!((tabs.active.as_deref(), tabs.open), (Some("files"), true));
        tabs.maximized = true;
        tabs.close(|_| true);
        assert_eq!(tabs, Tabs::default());
    }

    #[test]
    fn closing_several_keeps_a_sensible_tab_active() {
        let mut left = tabs("terminal");
        left.close_right_of("files");
        assert_eq!(
            (order(&left), left.active.as_deref()),
            (vec!["diff".to_owned(), "files".to_owned()], Some("files"))
        );
        let mut other = tabs("diff");
        other.close_others("file:a");
        assert_eq!(
            (order(&other), other.active.as_deref()),
            (vec!["file:a".to_owned()], Some("file:a"))
        );
    }

    #[test]
    fn previewing_preserves_kept_files_and_reuses_the_same_slot_until_edited() {
        let mut tabs = tabs("files");
        tabs.preview(Surface::File { path: "b".into() });
        tabs.show(Surface::Browser);
        tabs.preview(Surface::File { path: "a".into() });
        tabs.preview(Surface::File { path: "c".into() });
        assert_eq!(order(&tabs), ["diff", "files", "file:a", "terminal", "file:c", "browser"]);
        tabs.keep("file:c");
        tabs.preview(Surface::File { path: "d".into() });
        assert!(tabs.surface("file:c").is_some());
        tabs.close(|id| id == "file:d");
        assert!(tabs.preview.is_none());
    }

    #[test]
    fn moves_land_on_the_target_from_either_side() {
        let mut one = tabs("diff");
        one.move_to(&["diff".into()], "file:a");
        assert_eq!(order(&one), ["files", "file:a", "diff", "terminal"]);
        one.move_to(&["diff".into()], "files");
        assert_eq!(order(&one), ["diff", "files", "file:a", "terminal"]);
        let mut many = tabs("diff");
        many.move_to(&["file:a".into(), "terminal".into()], "diff");
        assert_eq!(order(&many), ["file:a", "terminal", "diff", "files"]);
    }

    #[test]
    fn old_picker_becomes_a_tab_and_the_same_device_on_two_hosts_is_distinct() {
        let mut tabs: Tabs = serde_json::from_str(
            r#"{"open":true,"active":"device","surfaces":[{"kind":"device"}],"device_title":"QA"}"#,
        )
        .unwrap();
        let phone = |host: &str| Surface::DeviceTab {
            target: t3_device::Target {
                key: (host.into(), "phone".into()),
                name: "Pixel".into(),
                platform: t3_device::Platform::Android,
            },
            title: None,
        };
        let local = phone("local");
        let remote = phone("other");
        tabs.picked("device", local.clone());
        tabs.show(Surface::Device);
        tabs.picked("device", remote.clone());
        assert!(tabs.is_showing(&remote));
        tabs.show(Surface::Device);
        tabs.picked("device", local.clone());
        assert_eq!(tabs.surfaces.len(), 2);
        assert!(tabs.is_showing(&local));
        assert!(
            matches!(tabs.active(), Some(Surface::DeviceTab { title: Some(name), .. }) if name == "QA")
        );
        let json = serde_json::to_string(&tabs).unwrap();
        let mut restored: Tabs = serde_json::from_str(&json).unwrap();
        restored.close(|id| id == local.id());
        assert!(restored.is_showing(&remote));
    }
}
