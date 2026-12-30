//! One local reading. Only the desktop and its bundled server's tree enter the totals.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Owner {
    App,
    Claude,
    Codex,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Group {
    pub owner: Owner,
    pub thread: Option<Arc<str>>,
    pub shared: bool,
}

impl Group {
    fn child(&self, name: &str, tag: Option<&str>, app_server: bool) -> Self {
        let owner = match name.trim_end_matches(".exe") {
            "claude" => Owner::Claude,
            "codex" => Owner::Codex,
            _ if self.owner == Owner::App => Owner::Other,
            _ => self.owner,
        };
        // A Codex app-server can serve multiple threads. Only explicitly tagged subtrees
        // below it belong to an individual thread.
        let thread =
            if app_server { None } else { tag.map(Arc::from).or_else(|| self.thread.clone()) };
        let shared = owner == Owner::Codex && (app_server || (self.shared && thread.is_none()));
        Self { owner, thread, shared }
    }
}

pub(super) struct Entry {
    pub pid: u32,
    pub name: String,
    pub group: Group,
    pub bytes: u64,
    pub cpu: Option<f64>,
}

#[derive(Default)]
pub(super) struct Baseline {
    at: Option<Instant>,
    ticks: HashMap<(u32, u64), u64>,
}

fn program(p: &Process) -> String {
    let name = p.name().to_string_lossy();
    if matches!(name.as_ref(), "node" | "node.exe" | "bun" | "bun.exe")
        && let Some(script) = p.cmd().get(1).and_then(|s| s.to_str())
    {
        let path = script.replace('\\', "/");
        if path.ends_with("/codex.js") || path.contains("/@openai/codex/") {
            return "codex".into();
        }
        if path.contains("/@anthropic-ai/claude-code/") {
            return "claude".into();
        }
    }
    name.into_owned()
}

pub(super) fn read(server: u32, previous: Baseline) -> Option<(Vec<Entry>, Baseline)> {
    let desktop = Pid::from_u32(std::process::id());
    let server = Pid::from_u32(server);
    let mut system = System::new().ok()?;
    let basic = ProcessRefreshKind::nothing().without_tasks();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, basic);
    if system.process(server)?.parent() != Some(desktop) {
        return None;
    }
    let mut children = HashMap::<Pid, Vec<Pid>>::new();
    for (&pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut ids = vec![desktop, server];
    let mut at = 1;
    while at < ids.len() {
        ids.extend(children.remove(&ids[at]).unwrap_or_default());
        at += 1;
    }
    // Only read arguments and thread tags inside this tree. Neither the full environment
    // nor command lines leave the worker or survive a sample.
    let details = basic
        .with_memory()
        .with_cpu()
        .with_environ(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&ids), true, details);
    // The server could have exited between the tree walk and the detailed read.
    if system.process(server)?.parent() != Some(desktop) {
        return None;
    }
    let now = Instant::now();
    let elapsed = previous.at.map(|at| now.duration_since(at).as_secs_f64());
    let mut baseline = Baseline { at: Some(now), ..Baseline::default() };
    let mut groups = HashMap::<Pid, Group>::new();
    let mut entries = Vec::new();
    for pid in ids {
        let Some(p) = system.process(pid) else { continue };
        let (name, group) = if pid == desktop || pid == server {
            let name = if pid == desktop { "Desktop" } else { "Local server" };
            (name.into(), Group { owner: Owner::App, thread: None, shared: false })
        } else {
            let Some(parent) = p.parent().and_then(|id| groups.get(&id)) else { continue };
            let name = program(p);
            let tag = p
                .environ()
                .iter()
                .find_map(|pair| pair.to_str()?.strip_prefix("T3CODE_THREAD_ID="))
                .filter(|s| !s.is_empty());
            let shared = name.trim_end_matches(".exe") == "codex"
                && p.cmd().iter().any(|arg| arg == "app-server");
            let group = parent.child(&name, tag, shared);
            (name, group)
        };
        groups.insert(pid, group.clone());
        let key = (pid.as_u32(), p.start_time());
        let ticks = p.accumulated_cpu_time();
        let cpu = previous
            .ticks
            .get(&key)
            .and_then(|old| ticks.checked_sub(*old))
            .zip(elapsed)
            .map(|(ms, seconds)| ms as f64 / (10.0 * seconds));
        baseline.ticks.insert(key, ticks);
        entries.push(Entry { name, group, bytes: p.memory(), cpu, pid: pid.as_u32() });
    }
    entries.sort_by_key(|p| std::cmp::Reverse(p.bytes));
    Some((entries, baseline))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn samples_only_the_requested_tree_and_keeps_cpu_baselines_by_process() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let mut server = Command::new("sh")
            .args(["-c", "T3CODE_THREAD_ID=checked sh -c 'echo ready; read line' <&0; exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(server.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let (first, baseline) = read(server.id(), Baseline::default()).unwrap();
        let (next, _) = read(server.id(), baseline).unwrap();
        drop(server.stdin.take());
        server.wait().unwrap();
        assert_eq!(first.len(), 3);
        assert!(first.iter().all(|p| p.cpu.is_none()));
        let child = next.iter().find(|p| p.group.thread.as_deref() == Some("checked")).unwrap();
        assert!(child.bytes > 0);
        assert!(child.cpu.is_some());
        assert!(read(std::process::id(), Baseline::default()).is_none());
    }

    #[test]
    fn shared_server_is_excluded_from_both_threads() {
        let app = Group { owner: Owner::App, thread: None, shared: false };
        let server = app.child("codex", Some("stale"), true);
        assert_eq!(server.thread, None);
        assert!(server.child("helper", None, false).shared);
        let first = server.child("sh", Some("a"), false).child("node", None, false);
        let second = server.child("sh", Some("b"), false);
        assert_eq!(first.thread.as_deref(), Some("a"));
        assert_eq!(second.thread.as_deref(), Some("b"));
        assert!(!first.shared && !second.shared);
        assert_eq!(first.owner, Owner::Codex);
        assert_eq!(
            app.child("claude.exe", Some("a"), false).child("chrome", None, false).owner,
            Owner::Claude
        );
        assert_eq!(app.child("node", None, false).owner, Owner::Other);
    }
}
