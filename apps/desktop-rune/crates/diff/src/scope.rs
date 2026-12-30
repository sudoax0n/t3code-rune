//! Which changes the panel shows, and the server request that reads them.

use std::sync::Arc;

use serde_json::{Value, json};
use t3_core::{App, ThreadRef};
use t3_prefs::ui_state;
use t3_store::{Store, ThreadDetail};

use crate::model::{Diffs, Panel};

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Everything on the branch since its base.
    #[default]
    Branch,
    Uncommitted,
    LatestTurn,
    /// The run whose changes to show.
    Turn(Arc<str>),
    /// Every turn of the thread together.
    Thread,
    Commit(Arc<str>),
}

impl Scope {
    pub fn is_git(&self) -> bool {
        matches!(self, Scope::Branch | Scope::Uncommitted | Scope::Commit(_))
    }
}

const DEFAULT_SCOPE: &str = "diff.scope";

pub fn default_scope(app: &App) -> Scope {
    match ui_state::get::<String>(app, DEFAULT_SCOPE).as_deref() {
        Some("unstaged") => Scope::Uncommitted,
        Some("latest") => Scope::LatestTurn,
        _ => Scope::Branch,
    }
}

/// The three general scopes are also where the next thread's panel starts.
pub fn remember_default(app: &mut App, scope: &Scope) {
    let name = match scope {
        Scope::Branch => "branch",
        Scope::Uncommitted => "unstaged",
        Scope::LatestTurn => "latest",
        _ => return,
    };
    ui_state::set(app, DEFAULT_SCOPE, &name);
}

#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub run: Arc<str>,
    pub count: i64,
    pub at: i64,
}

/// The thread's finished turns, newest first.
pub fn turns(detail: &ThreadDetail) -> Vec<Turn> {
    let in_repository = |scope: &str| {
        let scope = detail.checkpoint_scopes.iter().find(|candidate| &*candidate.id == scope);
        scope.is_some_and(|scope| scope.repository_path.is_some())
    };
    let mut turns: Vec<Turn> = detail
        .checkpoints
        .iter()
        .filter(|checkpoint| &*checkpoint.status != "stale" && !in_repository(&checkpoint.scope_id))
        .filter_map(|checkpoint| {
            Some(Turn {
                run: checkpoint.run_id.clone()?,
                count: checkpoint.app_run_ordinal?,
                at: checkpoint.captured_at.0,
            })
        })
        .collect();
    turns.sort_by_key(|turn| std::cmp::Reverse(turn.count));
    turns.dedup_by(|a, b| a.count == b.count);
    turns
}

/// A repository whose Git changes the thread can show, besides its own folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Repository {
    pub path: String,
    pub name: String,
    pub cwd: String,
}

/// The repositories the thread's turns changed, by name.
pub fn changed_repositories(detail: &ThreadDetail) -> Vec<Repository> {
    let mut found: Vec<Repository> = Vec::new();
    for scope in &detail.checkpoint_scopes {
        if let Some(path) = &scope.repository_path
            && !found.iter().any(|repository| repository.path == *path)
        {
            let name = scope.label.clone().unwrap_or_else(|| crate::paths::file_name(path).into());
            found.push(Repository { path: path.clone(), name, cwd: scope.cwd.clone() });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    found
}

/// The folder the thread works in.
pub fn thread_folder(app: &App, thread: &ThreadRef) -> Option<String> {
    t3_branch::project_folder(app, thread).map(|(_, cwd)| cwd.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    Git { cwd: String, scope: Scope, base: Option<String>, ignore_whitespace: bool },
    Turns { from: i64, to: i64, ignore_whitespace: bool },
}

impl Query {
    /// The part every read of this comparison shares, the file list as well as each patch.
    pub fn comparison(&self) -> Value {
        match self {
            Query::Git { cwd, scope, base, ignore_whitespace } => {
                let mut request = json!({
                    "cwd": cwd,
                    "ignoreWhitespace": ignore_whitespace,
                    "includeFileFingerprints": true,
                });
                match scope {
                    Scope::Commit(sha) => request["commitSha"] = json!(sha),
                    Scope::Uncommitted => request["sourceKind"] = json!("working-tree"),
                    _ => {
                        request["sourceKind"] = json!("branch-range");
                        if let Some(base) = base {
                            request["baseRef"] = json!(base);
                        }
                    }
                }
                request
            }
            Query::Turns { to, ignore_whitespace, .. } => {
                json!({ "toTurnCount": to, "ignoreWhitespace": ignore_whitespace })
            }
        }
    }

    pub fn source_kind(&self) -> &'static str {
        match self {
            Query::Git { scope: Scope::Uncommitted, .. } => "working-tree",
            Query::Git { scope: Scope::Commit(_), .. } => "commit",
            _ => "branch-range",
        }
    }
}

/// Why there is nothing to ask the server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Blocked {
    /// The thread is still arriving.
    Waiting,
    NoTurns,
    NoFolder,
}

/// What the panel should be showing now.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    pub scope: Scope,
    pub query: Result<Query, Blocked>,
    /// Changes when the thread did something that may have changed files, which makes the same
    /// query worth asking again.
    pub epoch: (usize, Option<i64>),
}

pub fn target(app: &App, thread: &ThreadRef) -> Target {
    let diffs = app.get::<Diffs>();
    let fallback = Panel::default();
    let panel = diffs.panel(thread).unwrap_or(&fallback);
    let store = app.get::<Store>();
    let detail = store.detail(thread).filter(|detail| detail.is_loaded());
    let turns = detail.map(turns).unwrap_or_default();
    // A draft has no turn history to wait for, including when Latest turn is the default.
    let draft = store.thread(thread).is_none() && t3_branch::draft(app, thread).is_some();
    let scope = settle(panel.scope.clone(), default_scope(app), &turns, detail.is_some() || draft);
    let ignore_whitespace = diffs.ignore_whitespace(app);
    let completed = store.thread(thread).and_then(|row| row.latest_run_completed_at);
    let query = match &scope {
        scope if scope.is_git() => match folder(app, thread, panel) {
            Some(cwd) => Ok(Query::Git {
                cwd,
                scope: scope.clone(),
                base: panel.base.clone().filter(|_| *scope == Scope::Branch),
                ignore_whitespace,
            }),
            None => Err(Blocked::NoFolder),
        },
        _ if detail.is_none() => Err(Blocked::Waiting),
        scope => {
            let turn = match scope {
                Scope::Turn(run) => turns.iter().find(|turn| turn.run == *run),
                _ => turns.first(),
            };
            turn.map(|turn| Query::Turns {
                from: if *scope == Scope::Thread { 0 } else { (turn.count - 1).max(0) },
                to: turn.count,
                ignore_whitespace,
            })
            .ok_or(Blocked::NoTurns)
        }
    };
    Target { scope, query, epoch: (turns.len(), completed.map(|at| at.0)) }
}

fn folder(app: &App, thread: &ThreadRef, panel: &Panel) -> Option<String> {
    let chosen = panel.repository.as_deref();
    let repository = chosen.and_then(|path| panel.repositories.iter().find(|r| r.path == path));
    repository.map(|repository| repository.cwd.clone()).or_else(|| thread_folder(app, thread))
}

/// Keeps the selection on something that exists: a turn that was rolled back gives way to the
/// newest one, and a thread without turns shows its branch.
fn settle(chosen: Option<Scope>, default: Scope, turns: &[Turn], loaded: bool) -> Scope {
    let explicit = chosen.is_some();
    let scope = chosen.unwrap_or(default);
    if !loaded {
        return scope;
    }
    match scope {
        Scope::Turn(run) if !turns.iter().any(|turn| turn.run == run) => {
            if turns.is_empty() {
                Scope::Branch
            } else {
                Scope::LatestTurn
            }
        }
        Scope::LatestTurn if turns.is_empty() && !explicit => Scope::Branch,
        scope => scope,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_with_latest_turn_selected_can_still_show_git_changes() {
        let mut app = App::default();
        let dir = std::env::temp_dir().join(&*t3_store::new_id());
        t3_prefs::register_in(&mut app, &dir);
        t3_store::register(&mut app);
        t3_branch::register(&mut app);
        crate::register(&mut app);
        let fixtures = t3_store::fixtures::fill(&mut app);
        let thread = ThreadRef { thread: "draft".into(), ..fixtures.long.clone() };
        let tx = &mut rune::Tx::default();
        t3_branch::begin_draft(&mut app, tx, &thread, fixtures.project);
        remember_default(&mut app, &Scope::LatestTurn);
        let target = target(&app, &thread);
        assert_eq!(target.scope, Scope::Branch);
        assert!(matches!(target.query, Ok(Query::Git { cwd, .. }) if cwd == "/home/dev/atlas"));
        assert_eq!(default_scope(&app), Scope::LatestTurn);
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn moving_a_draft_leaves_its_previous_repository_and_base_behind() {
        let mut app = App::default();
        t3_store::register(&mut app);
        t3_branch::register(&mut app);
        crate::register(&mut app);
        let fixtures = t3_store::fixtures::fill(&mut app);
        let thread = ThreadRef { thread: "draft".into(), ..fixtures.long };
        let tx = &mut rune::Tx::default();
        t3_branch::begin_draft(&mut app, tx, &thread, "harbor".into());
        let panel = app.get_mut::<Diffs>().panel_mut(&thread);
        panel.repository = Some("docs".into());
        panel.repositories.push(Repository {
            path: "docs".into(),
            name: "docs".into(),
            cwd: "/home/dev/harbor-docs".into(),
        });
        panel.base = Some("docs-main".into());
        assert!(t3_branch::move_draft(
            &mut app,
            tx,
            &thread,
            &thread.environment,
            &fixtures.project
        ));
        let moved = target(&app, &thread);
        assert!(
            matches!(moved.query, Ok(Query::Git { cwd, base: None, .. }) if cwd == "/home/dev/atlas")
        );
    }

    #[test]
    fn a_vanished_turn_gives_way_to_what_exists() {
        let turn = |run: &str, count| Turn { run: run.into(), count, at: 0 };
        let gone = || Some(Scope::Turn("gone".into()));
        assert_eq!(settle(gone(), Scope::Branch, &[turn("a", 1)], true), Scope::LatestTurn);
        assert_eq!(settle(gone(), Scope::Branch, &[], true), Scope::Branch);
        // Not known to be gone until the thread has arrived.
        assert_eq!(settle(gone(), Scope::Branch, &[], false), Scope::Turn("gone".into()));
        assert_eq!(settle(None, Scope::LatestTurn, &[], true), Scope::Branch);
    }
}
