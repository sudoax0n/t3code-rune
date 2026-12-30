//! Copies the threads of the official T3 Code app into this app's own database.
//!
//! The official database is only ever read. Threads this app has already are left as they are, so
//! copying again only adds what is new. The first copy brings the settings along.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune::{AppHandle, Tx};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use t3_core::App;
use t3_prefs::t;
use t3_store::Store;
use t3_ui::{Confirm, Toast, confirm, toast};

use crate::LOCAL;
use crate::copy_settings::{self, CopiedSettings};
use crate::own_server::restart_server;
use crate::paths::Home;
use crate::state::{Backend, Changed};

const DATABASE: &str = "statev2.sqlite";

/// Where copying the threads of the official T3 Code app stands.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ThreadCopy {
    #[default]
    Offered,
    Copying,
    /// It worked, in this run of the app. Copying again brings what was added since.
    Done,
}

#[derive(Default)]
pub struct Copier {
    source: Option<Home>,
    /// Tells the server's thread to copy before it starts the server again.
    asked: Arc<AtomicBool>,
    status: ThreadCopy,
    /// Waits for the server, so the threads are there when the user hears of them.
    result: Option<Result<Copied, String>>,
    /// The server's settings from before the copy, until it has read the copied ones.
    pub settings_before: Option<Vec<u8>>,
}

#[derive(Debug, Default, PartialEq)]
struct Copied {
    threads: i64,
    /// Threads left out because an agent is still working on them over there.
    working: i64,
    settings: Option<CopiedSettings>,
}

type Failed = Box<dyn std::error::Error>;

impl Copier {
    pub fn new(own: Option<&Home>) -> Self {
        Self { source: own.and_then(source), ..Self::default() }
    }

    /// Runs on the server's thread before every start, while nothing has the database open.
    pub fn before_start(&self, handle: AppHandle<App>) -> Box<dyn FnMut(&Home) + Send> {
        let (source, asked) = (self.source.clone(), Arc::clone(&self.asked));
        Box::new(move |own| {
            let Some(source) = source.as_ref().filter(|_| asked.swap(false, Ordering::Relaxed))
            else {
                return;
            };
            let result = copy(source, own);
            handle.update(move |app: &mut App, _: &mut Tx| {
                app.get_mut::<Backend>().copier.result = Some(result);
            });
        })
    }
}

/// `None` when there is nothing to copy from, or this app does not run the local server.
pub fn status(app: &App) -> Option<ThreadCopy> {
    let backend = app.get::<Backend>();
    backend.entry(LOCAL)?.server.as_ref()?;
    backend.copier.source.as_ref()?;
    Some(backend.copier.status)
}

/// The server restarts to copy, which matters only while an agent works.
pub fn ask(app: &mut App, tx: &mut Tx) {
    let local = crate::connection(app, LOCAL).and_then(|local| local.environment.as_ref());
    let is_working = app
        .get::<Store>()
        .threads()
        .any(|(environment, thread)| Some(environment) == local && thread.is_working());
    if !is_working {
        start(app, tx);
        return;
    }
    let question = Confirm::new(t(app, "Copy threads from T3 Code?", &[]))
        .body(t(
            app,
            "T3 Code Rune restarts its server to copy them. Running agents stop when it restarts.",
            &[],
        ))
        .action(t(app, "Copy", &[]))
        .cancel_label(t(app, "Cancel", &[]));
    confirm(app, tx, question.on_confirm(start));
}

fn start(app: &mut App, tx: &mut Tx) {
    if status(app).is_none_or(|status| status == ThreadCopy::Copying) {
        return;
    }
    let copier = &mut app.get_mut::<Backend>().copier;
    copier.status = ThreadCopy::Copying;
    copier.asked.store(true, Ordering::Relaxed);
    restart_server(app, tx, LOCAL);
    app.emit(tx, Changed);
}

/// The server is up again, or could not start. When it `gave_up` before the copy, nothing was
/// copied, and a later start must not do it unasked.
pub fn on_settled(app: &mut App, tx: &mut Tx, gave_up: bool) {
    let copier = &mut app.get_mut::<Backend>().copier;
    let Some(result) = copier.result.take() else {
        if gave_up && copier.asked.swap(false, Ordering::Relaxed) {
            copier.status = ThreadCopy::Offered;
        }
        return;
    };
    copier.status = if result.is_ok() { ThreadCopy::Done } else { ThreadCopy::Offered };
    let told = match result {
        Ok(Copied { threads, working, settings }) => {
            let has_settings = settings.is_some();
            if let Some(settings) = settings {
                let before = copy_settings::finish(app, tx, settings);
                app.get_mut::<Backend>().copier.settings_before = Some(before);
            }
            let count = [("count", threads.into())];
            let told = match (threads > 0, has_settings) {
                (true, true) => {
                    let words = "{count, plural, one {Copied {count} thread and your settings from T3 Code} other {Copied {count} threads and your settings from T3 Code}}";
                    Toast::success(t(app, words, &count))
                }
                (true, false) => {
                    let words = "{count, plural, one {Copied {count} thread from T3 Code} other {Copied {count} threads from T3 Code}}";
                    Toast::success(t(app, words, &count))
                }
                (false, true) => Toast::success(t(app, "Copied your settings from T3 Code", &[])),
                (false, false) => Toast::info(t(app, "No new threads to copy", &[])),
            };
            if working > 0 {
                let words = "{count, plural, one {{count} thread is still working. Copy again when it is done.} other {{count} threads are still working. Copy again when they are done.}}";
                told.description(t(app, words, &[("count", working.into())]))
            } else {
                told
            }
        }
        Err(error) => Toast::error(t(app, "Could not copy from T3 Code", &[]))
            .description(t(app, "No threads were copied.", &[]))
            .details(error),
    };
    toast(app, tx, told);
}

/// The official app's home, unless it has no database or is this app's home too.
fn source(own: &Home) -> Option<Home> {
    let official = Home::at(std::env::home_dir()?.join(".t3"));
    let database = official.state.join(DATABASE);
    (database.is_file() && !official.is_same(own)).then_some(official)
}

/// Copies what `to` does not have yet, all of it or nothing. No server may be using `to`.
fn copy(from: &Home, to: &Home) -> Result<Copied, String> {
    try_copy(from, to).map_err(|error| error.to_string())
}

fn try_copy(from: &Home, to: &Home) -> Result<Copied, Failed> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI;
    let mut db = Connection::open_with_flags(to.state.join(DATABASE), flags)?;
    let source = url::Url::from_file_path(from.state.join(DATABASE))
        .map_err(|()| "the T3 Code folder has no absolute path")?;
    // The write-ahead log would hold all of it a second time. The server turns it on again when it
    // opens the database, and undoes a copy that was cut short.
    db.pragma_update(None, "journal_mode", "TRUNCATE")?;
    // In KiB. With the usual 2 MB, years of threads write the same pages out several times.
    db.pragma_update(None, "cache_size", -256 * 1024)?;
    db.execute("ATTACH ?1 AS source", [format!("{source}?mode=ro")])?;
    // One transaction also reads the source as of one moment, even while its app is writing.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut copied = choose(&tx, from, to)?;
    let is_new = tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM main.orchestration_v2_projection_threads)",
        [],
        |row| row.get(0),
    )?;
    // A new subagent of a thread that is here counts for nothing in `threads`, but comes along.
    let has_new =
        tx.query_row("SELECT EXISTS (SELECT 1 FROM new_threads)", [], |row| row.get(0))?;
    if has_new {
        copy_rows(&tx)?;
        let [theirs, own] = [from, to].map(|home| home.state.join("attachments"));
        // Messages name their files by an id that is never reused, so one that is here is the same.
        copy_new_files(&theirs, &own, |_| true)?;
    }
    let projects = tx
        .prepare("SELECT source_id, target_id FROM project_map")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<HashMap<_, _>, _>>()?;
    // Before the threads are kept: with threads here, the next try would take the settings here
    // for the user's own choices.
    copied.settings = copy_settings::copy(from, to, is_new, &projects)?;
    tx.commit()?;
    Ok(copied)
}

/// Fills `project_map` with where each project's threads go, and `new_threads`.
fn choose(tx: &Transaction, from: &Home, to: &Home) -> Result<Copied, Failed> {
    // Two projects for one folder would split its threads, so a folder this app knows keeps its
    // project. Threads without a project share one in each app's own `scratch` folder. A project
    // that was removed here stays removed.
    tx.execute(
        "CREATE TEMP TABLE project_map AS
         SELECT project_id AS source_id, root, COALESCE(
             (SELECT project_id FROM main.projection_projects
              WHERE workspace_root = root AND deleted_at IS NULL),
             project_id
         ) AS target_id
         FROM (
             SELECT project_id,
                 CASE workspace_root WHEN ?1 THEN ?2 ELSE workspace_root END AS root
             FROM source.projection_projects WHERE deleted_at IS NULL
         )
         WHERE target_id NOT IN (
             SELECT project_id FROM main.projection_projects WHERE deleted_at IS NOT NULL
         )",
        [from, to].map(|home| home.base.join("scratch").to_string_lossy().into_owned()),
    )?;
    // Work that is still going on belongs to the other app: this one would start it a second time.
    // A thread and its subagents report to each other, so they are copied together or not at all.
    tx.execute_batch(
        "CREATE TEMP TABLE families AS
         SELECT thread_id, project_id,
             COALESCE(json_extract(payload_json, '$.lineage.rootThreadId'), thread_id) AS root,
             deleted_at IS NULL AND json_extract(
                 payload_json, '$.lineage.relationshipToParent'
             ) IS NOT 'subagent' AS is_listed
         FROM source.orchestration_v2_projection_threads WHERE json_valid(payload_json);

         CREATE TEMP TABLE working AS
         SELECT DISTINCT root FROM families WHERE thread_id IN (
             SELECT thread_id FROM source.orchestration_v2_projection_runs
             WHERE status IN ('preparing', 'starting', 'running', 'waiting')
                 OR CASE WHEN json_valid(payload_json) THEN
                     status = 'queued' AND json_extract(payload_json, '$.queueHeld') IS NOT 1
                     OR json_type(payload_json, '$.delegatedCompletion.delivery') IS 'object'
                 END
             UNION ALL
             SELECT thread_id FROM source.orchestration_v2_projection_subagents
             WHERE origin = 'app_owned' AND status IN ('pending', 'running', 'waiting')
         );

         CREATE TEMP TABLE new_threads AS
         SELECT thread_id, is_listed, root IN (SELECT root FROM working) AS is_working
         FROM families
         WHERE project_id IN (SELECT source_id FROM project_map)
             AND thread_id NOT IN (SELECT thread_id FROM main.orchestration_v2_projection_threads);",
    )?;
    let listed = |is_working: bool| {
        let count = "SELECT count(*) FROM new_threads WHERE is_listed AND is_working = ?1";
        tx.query_row(count, [is_working], |row| row.get(0))
    };
    let copied = Copied { threads: listed(false)?, working: listed(true)?, settings: None };
    tx.execute("DELETE FROM new_threads WHERE is_working", [])?;
    tx.execute("CREATE UNIQUE INDEX temp.new_thread_ids ON new_threads (thread_id)", [])?;
    Ok(copied)
}

/// A thread as this app may have it: in its project here, and without what the other app is still
/// doing for it. Both would wake the agent for the same pull request or usage limit, and a guest
/// link only opens over there.
const THREAD: &str = "json_remove(json_replace(json_set(
        CASE json_type(t.payload_json, '$.pullRequests') WHEN 'array' THEN
            json_set(t.payload_json, '$.pullRequests', json((
                SELECT json_group_array(json(json_remove(value, '$.watch')))
                FROM json_each(t.payload_json, '$.pullRequests')
            )))
        ELSE t.payload_json END,
        '$.projectId', (SELECT target_id FROM project_map WHERE source_id = t.project_id)
    ), '$.limitRecovery.autoResume', json('false')), '$.guestShare')";

fn copy_rows(tx: &Transaction) -> Result<(), Failed> {
    const NEW: &str = "t.thread_id IN (SELECT thread_id FROM new_threads)";
    const PROJECT: &str = "(SELECT target_id FROM project_map WHERE source_id = t.project_id)";
    insert(
        tx,
        "projection_projects",
        "t.project_id IN (SELECT source_id FROM project_map WHERE source_id = target_id)",
        &[("workspace_root", "(SELECT root FROM project_map WHERE source_id = t.project_id)")],
    )?;
    // The triggers that count items and index messages look at the thread, so it goes first.
    let thread = [("project_id", PROJECT), ("payload_json", THREAD)];
    insert(tx, "orchestration_v2_projection_threads", NEW, &thread)?;
    for table in [
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_turn_items",
        "orchestration_v2_turn_item_positions",
        "orchestration_v2_projection_messages",
        "orchestration_v2_projection_subagents",
        "orchestration_v2_projection_plans",
        "orchestration_v2_projection_runtime_requests",
        "orchestration_v2_projection_checkpoint_scopes",
        "orchestration_v2_projection_checkpoints",
        "orchestration_v2_projection_context_handoffs",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_provider_turns",
        "orchestration_v2_projection_provider_session_bindings",
        "mcp_app_model_context",
        "orchestration_v2_legacy_imports",
    ] {
        insert(tx, table, NEW, &[])?;
    }
    insert(
        tx,
        "orchestration_v2_projection_context_transfers",
        "t.source_thread_id IN (SELECT thread_id FROM new_threads)
         OR t.target_thread_id IN (SELECT thread_id FROM new_threads)",
        &[],
    )?;
    // The agent processes run under the other server. A session that looks open makes this one
    // continue its thread after a restart.
    insert(
        tx,
        "orchestration_v2_projection_provider_sessions",
        "t.thread_id IN (SELECT thread_id FROM new_threads) OR t.provider_session_id IN (
             SELECT provider_session_id
             FROM source.orchestration_v2_projection_provider_session_bindings
             WHERE thread_id IN (SELECT thread_id FROM new_threads)
         )",
        &[
            ("status", "CASE t.status WHEN 'error' THEN 'error' ELSE 'stopped' END"),
            (
                "payload_json",
                "CASE t.status WHEN 'error' THEN t.payload_json
                 ELSE json_set(t.payload_json, '$.status', 'stopped') END",
            ),
        ],
    )?;
    // The server reads a thread from before version 2 out of this table when it is first opened.
    insert(
        tx,
        "projection_thread_messages",
        "t.thread_id IN (
             SELECT thread_id FROM source.orchestration_v2_legacy_imports
             WHERE transcript_imported_at IS NULL
                 AND thread_id IN (SELECT thread_id FROM new_threads)
         )",
        &[],
    )
}

/// Copies the rows of `t` that match, in the columns both databases have: the two apps are not
/// always on the same version. `changed` gives other values for some columns.
fn insert(
    tx: &Transaction,
    table: &str,
    matching: &str,
    changed: &[(&str, &str)],
) -> Result<(), Failed> {
    let mut shared = tx.prepare_cached(
        "SELECT name FROM pragma_table_info(?1, 'main')
         WHERE name IN (SELECT name FROM pragma_table_info(?1, 'source'))",
    )?;
    let columns: Vec<String> =
        shared.query_map([table], |row| row.get(0))?.collect::<Result<_, _>>()?;
    if columns.is_empty() {
        return Ok(());
    }
    let values = columns.iter().map(|column| {
        let other = changed.iter().find(|(name, _)| name == column);
        other.map_or_else(|| format!("t.{column}"), |(_, value)| (*value).to_owned())
    });
    let values = values.collect::<Vec<_>>().join(", ");
    let columns = columns.join(", ");
    tx.execute(
        &format!(
            "INSERT INTO main.{table} ({columns}) SELECT {values} FROM source.{table} AS t
             WHERE {matching} ON CONFLICT DO NOTHING"
        ),
        [],
    )?;
    Ok(())
}

/// Copies the files with a wanted name that `to` does not have.
pub fn copy_new_files(
    from: &Path,
    to: &Path,
    is_wanted: impl Fn(&str) -> bool,
) -> std::io::Result<()> {
    let files = match std::fs::read_dir(from) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    crate::paths::create_private_dir(to)?;
    for file in files {
        let file = file?;
        let target = to.join(file.file_name());
        let is_wanted = file.file_name().to_str().is_some_and(&is_wanted);
        if !is_wanted || !file.file_type()?.is_file() || target.exists() {
            continue;
        }
        // The server clears away `.part` files, such as one that a crash leaves behind here.
        let partial = to.join(format!("{}.part", crate::random::hex::<8>()));
        let written =
            std::fs::copy(file.path(), &partial).and_then(|_| std::fs::rename(&partial, &target));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&partial);
            // The other app may have deleted it just now.
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(error);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::{Value, json};

    use super::*;

    /// The columns that matter here. `mcp_app_model_context` stands for a table only one side has.
    const TABLES: &str = "
        CREATE TABLE projection_projects (
            project_id TEXT PRIMARY KEY, title TEXT, workspace_root TEXT NOT NULL, deleted_at TEXT
        );
        CREATE TABLE orchestration_v2_projection_threads (
            thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, deleted_at TEXT, payload_json TEXT
        );
        CREATE TABLE orchestration_v2_projection_runs (
            run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, status TEXT, payload_json TEXT
        );
        CREATE TABLE orchestration_v2_projection_subagents (
            subagent_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, origin TEXT, status TEXT
        );
        CREATE TABLE orchestration_v2_projection_messages (
            message_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, text TEXT
        );
        CREATE TABLE orchestration_v2_projection_provider_sessions (
            provider_session_id TEXT PRIMARY KEY, thread_id TEXT, status TEXT, payload_json TEXT
        );
        CREATE TABLE orchestration_v2_projection_provider_session_bindings (
            provider_session_id TEXT, thread_id TEXT, PRIMARY KEY (provider_session_id, thread_id)
        );
        CREATE TABLE orchestration_v2_projection_context_transfers (
            transfer_id TEXT PRIMARY KEY, source_thread_id TEXT, target_thread_id TEXT
        );
        CREATE TABLE orchestration_v2_legacy_imports (
            thread_id TEXT PRIMARY KEY, transcript_imported_at TEXT
        );
        CREATE TABLE projection_thread_messages (message_id TEXT PRIMARY KEY, thread_id TEXT);";

    struct Homes {
        dir: PathBuf,
        official: Home,
        own: Home,
    }

    impl Drop for Homes {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Homes {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("t3-copy-{}", crate::random::hex::<8>()));
            // A space and a `?` must survive the way into the database's address.
            let (official, own) = (Home::at(dir.join("a ?b/.t3")), Home::at(dir.join("own")));
            for home in [&official, &own] {
                home.create().unwrap();
                Connection::open(home.state.join(DATABASE)).unwrap().execute_batch(TABLES).unwrap();
            }
            // These tests are about threads.
            std::fs::write(own.state.join(copy_settings::DONE), "").unwrap();
            // The official app is on a newer version.
            run(
                &official,
                "ALTER TABLE orchestration_v2_projection_messages ADD COLUMN later TEXT;
                 CREATE TABLE mcp_app_model_context (thread_id TEXT);",
            );
            Self { dir, official, own }
        }

        fn copy(&self) -> Copied {
            copy(&self.official, &self.own).unwrap()
        }
    }

    fn copied(threads: i64, working: i64) -> Copied {
        Copied { threads, working, settings: None }
    }

    fn run(home: &Home, sql: &str) {
        Connection::open(home.state.join(DATABASE)).unwrap().execute_batch(sql).unwrap();
    }

    fn project(home: &Home, id: &str, root: &str) {
        let sql = "INSERT INTO projection_projects VALUES (?1, ?1, ?2, NULL)";
        let db = Connection::open(home.state.join(DATABASE)).unwrap();
        db.execute(sql, [id, root]).unwrap();
    }

    /// A thread with one finished run and one message.
    fn thread(home: &Home, id: &str, project: &str, payload: &Value) {
        let db = Connection::open(home.state.join(DATABASE)).unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, ?2, NULL, ?3)",
            [id, project, &payload.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES (?1, ?1, 'completed', '{}')",
            [id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, text)
             VALUES (?1, ?1, 'hello')",
            [id],
        )
        .unwrap();
    }

    fn list(home: &Home, sql: &str) -> Vec<String> {
        let db = Connection::open(home.state.join(DATABASE)).unwrap();
        let mut rows = db.prepare(sql).unwrap();
        rows.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    const THREADS: &str = "SELECT thread_id || ' in ' || project_id
         FROM orchestration_v2_projection_threads ORDER BY thread_id";
    const MESSAGES: &str =
        "SELECT message_id FROM orchestration_v2_projection_messages ORDER BY message_id";

    #[test]
    fn copies_threads_once_and_keeps_what_is_here() {
        let homes = Homes::new();
        project(&homes.official, "p", "/work/app");
        thread(&homes.official, "a", "p", &json!({}));
        std::fs::create_dir(homes.official.state.join("attachments")).unwrap();
        std::fs::write(homes.official.state.join("attachments/image.png"), "png").unwrap();

        assert_eq!(homes.copy(), copied(1, 0));
        assert_eq!(list(&homes.own, THREADS), ["a in p"]);
        assert_eq!(list(&homes.own, MESSAGES), ["a"]);
        assert_eq!(std::fs::read(homes.own.state.join("attachments/image.png")).unwrap(), b"png");

        // Edited here, continued there, and a new one there.
        run(&homes.own, "UPDATE orchestration_v2_projection_messages SET text = 'mine'");
        run(
            &homes.official,
            "INSERT INTO orchestration_v2_projection_messages VALUES ('a2', 'a', 'more', NULL)",
        );
        thread(&homes.official, "b", "p", &json!({}));
        assert_eq!(homes.copy(), copied(1, 0));
        assert_eq!(homes.copy(), copied(0, 0));
        assert_eq!(list(&homes.own, MESSAGES), ["a", "b"]);
        let texts = "SELECT text FROM orchestration_v2_projection_messages ORDER BY message_id";
        assert_eq!(list(&homes.own, texts), ["mine", "hello"]);
    }

    #[test]
    fn a_project_is_found_by_its_folder_and_a_removed_one_stays_removed() {
        let homes = Homes::new();
        let scratch = |home: &Home| home.base.join("scratch").to_string_lossy().into_owned();
        project(&homes.official, "theirs", "/work/app");
        project(&homes.official, "gone", "/work/gone");
        project(&homes.official, "scratch", &scratch(&homes.official));
        project(&homes.own, "mine", "/work/app");
        project(&homes.own, "gone", "/work/gone");
        run(&homes.own, "UPDATE projection_projects SET deleted_at = 'then' WHERE title = 'gone'");
        for (id, project) in [("a", "theirs"), ("b", "gone"), ("c", "scratch")] {
            thread(&homes.official, id, project, &json!({ "projectId": project }));
        }

        assert_eq!(homes.copy(), copied(2, 0));
        assert_eq!(list(&homes.own, THREADS), ["a in mine", "c in scratch"]);
        let named = "SELECT json_extract(payload_json, '$.projectId')
             FROM orchestration_v2_projection_threads ORDER BY thread_id";
        assert_eq!(list(&homes.own, named), ["mine", "scratch"]);
        let root = "SELECT workspace_root FROM projection_projects WHERE project_id = 'scratch'";
        assert_eq!(list(&homes.own, root), [scratch(&homes.own)]);
    }

    #[test]
    fn a_family_at_work_waits_for_the_next_copy() {
        let homes = Homes::new();
        let child = json!({
            "lineage": { "rootThreadId": "parent", "relationshipToParent": "subagent" }
        });
        project(&homes.official, "p", "/work/app");
        thread(&homes.official, "parent", "p", &json!({}));
        thread(&homes.official, "child", "p", &child);
        thread(&homes.official, "held", "p", &json!({}));
        run(
            &homes.official,
            r#"UPDATE orchestration_v2_projection_runs SET status = 'running' WHERE run_id = 'child';
               UPDATE orchestration_v2_projection_runs
               SET status = 'queued', payload_json = '{"queueHeld":true}' WHERE run_id = 'held'"#,
        );

        assert_eq!(homes.copy(), copied(1, 1));
        assert_eq!(list(&homes.own, THREADS), ["held in p"]);
        run(&homes.official, "UPDATE orchestration_v2_projection_runs SET status = 'completed'");
        assert_eq!(homes.copy(), copied(1, 0));
        assert_eq!(list(&homes.own, THREADS), ["child in p", "held in p", "parent in p"]);

        thread(&homes.official, "child2", "p", &child);
        assert_eq!(homes.copy(), copied(0, 0));
        assert_eq!(
            list(&homes.own, THREADS),
            ["child in p", "child2 in p", "held in p", "parent in p"]
        );
    }

    #[test]
    fn nothing_the_other_app_still_does_starts_here_too() {
        let homes = Homes::new();
        let payload = json!({
            "title": "Fix it",
            "guestShare": { "id": "s" },
            "limitRecovery": { "autoResume": true, "at": 1 },
            "pullRequests": [{ "url": "u", "watch": { "on": true } }, { "url": "v" }],
        });
        project(&homes.official, "p", "/work/app");
        thread(&homes.official, "a", "p", &payload);
        run(
            &homes.official,
            r#"INSERT INTO orchestration_v2_projection_provider_sessions VALUES
                   ('open', NULL, 'ready', '{"status":"ready"}'),
                   ('failed', 'a', 'error', '{"status":"error"}'),
                   ('other', 'elsewhere', 'ready', '{"status":"ready"}');
               INSERT INTO orchestration_v2_projection_provider_session_bindings
               VALUES ('open', 'a')"#,
        );

        homes.copy();
        let payloads =
            list(&homes.own, "SELECT payload_json FROM orchestration_v2_projection_threads");
        assert_eq!(
            serde_json::from_str::<Value>(&payloads[0]).unwrap(),
            json!({
                "title": "Fix it",
                "projectId": "p",
                "limitRecovery": { "autoResume": false, "at": 1 },
                "pullRequests": [{ "url": "u" }, { "url": "v" }],
            })
        );
        let sessions = "SELECT provider_session_id || status || payload_json
             FROM orchestration_v2_projection_provider_sessions ORDER BY provider_session_id";
        assert_eq!(
            list(&homes.own, sessions),
            [r#"failederror{"status":"error"}"#, r#"openstopped{"status":"stopped"}"#]
        );
    }

    #[test]
    fn a_server_that_gives_up_takes_the_request_with_it() {
        let homes = Homes::new();
        let mut app = App::default();
        app.insert(Backend::new(Ok(homes.own.clone())));
        let copier = &mut app.get_mut::<Backend>().copier;
        copier.status = ThreadCopy::Copying;
        copier.asked.store(true, Ordering::Relaxed);

        // It tries again by itself, so the copy still comes.
        on_settled(&mut app, &mut Tx::default(), false);
        assert_eq!(app.get::<Backend>().copier.status, ThreadCopy::Copying);
        on_settled(&mut app, &mut Tx::default(), true);
        let copier = &app.get::<Backend>().copier;
        assert_eq!(copier.status, ThreadCopy::Offered);
        assert!(!copier.asked.load(Ordering::Relaxed));
    }

    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let homes = Homes::new();
        project(&homes.official, "p", "/work/app");
        thread(&homes.official, "a", "p", &json!({}));
        // Not a folder, so the files cannot be copied after the rows were.
        std::fs::create_dir(homes.official.state.join("attachments")).unwrap();
        std::fs::write(homes.own.state.join("attachments"), "").unwrap();

        assert!(copy(&homes.official, &homes.own).is_err());
        assert!(list(&homes.own, THREADS).is_empty());
        assert!(list(&homes.own, "SELECT project_id FROM projection_projects").is_empty());

        // Their folder cannot be read.
        std::fs::remove_file(homes.own.state.join("attachments")).unwrap();
        std::fs::remove_dir(homes.official.state.join("attachments")).unwrap();
        std::fs::write(homes.official.state.join("attachments"), "").unwrap();
        assert!(copy(&homes.official, &homes.own).is_err());
        assert!(list(&homes.own, THREADS).is_empty());
    }
}
