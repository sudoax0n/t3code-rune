use std::fs;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use t3_core::intent::Disconnected;

use super::*;
use crate::shell::ShellEvent;
use crate::*;

/// A folder of its own, gone when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("t3-saved-{}", new_id())))
    }

    fn disk(&self) -> Disk {
        Disk::new(self.0.clone())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn started(folder: &Folder) -> (App, Tx) {
    let mut app = App::default();
    register(&mut app);
    keep_on_disk(&mut app, folder.0.clone());
    (app, Tx::default())
}

/// An app with the fixtures in it, and those on disk.
fn filled(folder: &Folder) -> (App, Tx, fixtures::Fixtures) {
    let (mut app, tx) = started(folder);
    let shown = fixtures::fill(&mut app);
    save_later(&mut app, Key::List(shown.long.environment.clone()));
    save_later(&mut app, Key::Thread(shown.long.clone()));
    save_later(&mut app, Key::Thread(shown.asking.clone()));
    flush(&mut app);
    (app, tx, shown)
}

/// What the next start does, without a UI thread to hand the results to.
fn restarted(folder: &Folder, open: &ThreadRef) -> (App, Tx) {
    let (mut app, mut tx) = started(folder);
    for list in folder.disk().lists() {
        show_list(&mut app, &mut tx, list);
    }
    open_thread(&mut app, open);
    if let Some(event) = folder.disk().thread(open) {
        show_thread(&mut app, &mut tx, open.clone(), event);
    }
    (app, tx)
}

fn sorted(detail: &ThreadDetail) -> Value {
    let mut copy = serde_json::to_value(detail.to_saved(disk::THREAD_LIMIT).unwrap()).unwrap();
    for list in ["messages", "turnItems"] {
        let list = copy["projection"][list].as_array_mut().unwrap();
        list.sort_by_key(|record| record["id"].to_string());
    }
    copy
}

#[test]
fn a_restart_shows_what_was_there_and_says_it_is_stale() {
    let folder = Folder::new();
    let (before, _, shown) = filled(&folder);
    let (after, _) = restarted(&folder, &shown.long);
    let (before, after) = (before.get::<Store>(), after.get::<Store>());

    let shells = [before, after].map(|store| store.shell(fixtures::ENVIRONMENT).unwrap());
    let rows = shells.map(|shell| {
        let threads: Vec<_> = shell.threads().map(|it| serde_json::to_value(&**it)).collect();
        let projects: Vec<_> = shell.projects().map(|it| serde_json::to_value(&**it)).collect();
        (threads.into_iter().flatten().collect::<Vec<_>>(), projects.into_iter().flatten().count())
    });
    assert_eq!(rows[0], rows[1]);
    assert!(!shells[0].is_stale() && shells[1].is_loaded() && shells[1].is_stale());
    assert_eq!(after.status(&shown.long), ThreadStatus::Offline);

    let details = [before, after].map(|store| store.detail(&shown.long).unwrap());
    assert_eq!(sorted(details[0]), sorted(details[1]));
    assert_eq!(details[0].rows(), details[1].rows());
    for (old, new) in details[0].items().zip(details[1].items()) {
        assert_eq!((&old.body, old.utf16), (&new.body, new.utf16));
    }
    assert_eq!(details[1].state, DetailState::Stale);
}

#[test]
fn commands_on_a_saved_thread_stay_refused() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    app.insert(0);
    let refused = |app: &mut App, _: &mut Tx, result: Result<(), RpcError>| {
        assert!(matches!(result, Err(RpcError::Disconnected(_))));
        *app.get_mut::<i32>() += 1;
    };
    rename(&mut app, &mut tx, &shown.long, "Other", refused);
    send_message(&mut app, &mut tx, &shown.long, NewMessage::text("Hi"), move |app, tx, sent| {
        refused(app, tx, sent.map(drop));
    });
    assert_eq!(*app.get::<i32>(), 2);
}

#[test]
fn the_servers_answer_replaces_what_was_saved() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    let store = app.get_mut::<Store>();
    let shell = store.environments.get_mut(fixtures::ENVIRONMENT).unwrap();
    let thread = json!({ "id": "long", "projectId": "atlas", "title": "New" });
    // Even one from a server that started over, whose events count from the beginning.
    let list = json!({ "kind": "snapshot", "snapshot": { "snapshotSequence": 0,
        "projects": [{ "id": "atlas" }], "threads": [thread] } });
    shell.apply(ShellEvent::read(list));
    assert!(!shell.is_stale());
    assert_eq!((shell.threads().len(), shell.projects().len()), (1, 1));
    let detail = &mut store.details.get_mut(&shown.long).unwrap().detail;
    let answer = json!({ "kind": "snapshot", "snapshotSequence": 0,
        "projection": { "thread": thread } });
    detail.apply(DetailEvent::read(answer).unwrap());
    assert_eq!((detail.state.clone(), detail.rows().len()), (DetailState::Live, 0));

    // A copy that comes off the disk after that is too late.
    for list in folder.disk().lists() {
        show_list(&mut app, &mut tx, list);
    }
    let event = folder.disk().thread(&shown.long).unwrap();
    show_thread(&mut app, &mut tx, shown.long.clone(), event);
    let store = app.get::<Store>();
    assert_eq!(store.threads().count(), 1);
    assert_eq!(store.detail(&shown.long).unwrap().rows().len(), 0);
}

#[test]
fn a_restart_asks_what_changed_since_a_recent_list() {
    let folder = Folder::new();
    let (mut app, _) = started(&folder);
    let home: EnvironmentId = "local".into();
    let shell = app.get_mut::<Store>().environments.entry(home.clone()).or_default();
    shell.subscribe_payload(Some("1 5"));
    let list = json!({ "kind": "snapshot", "snapshot": { "snapshotSequence": 7,
        "eventLogId": "log", "projects": [], "threads": [{ "id": "t", "projectId": "p" }] } });
    shell.apply(ShellEvent::read(list));
    shell.set_stale();
    assert_eq!(shell.subscribe_payload(Some("1 5"))["eventLogId"], "log");
    shell.apply(ShellEvent::read(json!({
        "kind": "synchronized", "throughSequence": 9, "eventLogId": "new-run"
    })));
    save_later(&mut app, Key::List(home));
    flush(&mut app);

    let after = || {
        let (mut app, mut tx) = started(&folder);
        for list in folder.disk().lists() {
            show_list(&mut app, &mut tx, list);
        }
        let shell = app.get_mut::<Store>().environments.get_mut("local").unwrap();
        shell.subscribe_payload(Some("1 5"))
    };
    let request = after();
    assert_eq!(request["afterSequence"], 9);
    assert_eq!(request["eventLogId"], "new-run");
    let path = folder.disk().list_path("local");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    file["event"]["snapshot"]["origin"]["at"] = json!(Timestamp(0));
    fs::write(&path, file.to_string()).unwrap();
    assert!(after()["afterSequence"].is_null(), "too old to trust");
}

#[test]
fn damaged_and_older_files_are_dropped() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let disk = folder.disk();
    let (list, thread) = (disk.list_path(fixtures::ENVIRONMENT), disk.thread_path(&shown.long));
    let whole = fs::read_to_string(&thread).unwrap();
    let older = whole.replacen("\"version\":1", "\"version\":0", 1);
    let other = whole.replacen("\"name\":\"long\"", "\"name\":\"LONG\"", 1);
    for text in [&whole[..whole.len() / 2], "", "\0\0\0\0", "[]", &older, &other] {
        fs::write(&thread, text).unwrap();
        assert!(disk.thread(&shown.long).is_none());
        assert!(!thread.exists());
    }
    fs::write(&list, "{\"version\":1").unwrap();
    let (app, _) = restarted(&folder, &shown.asking);
    assert!(app.get::<Store>().shells().next().is_none());
    assert!(!list.exists());
    assert!(app.get::<Store>().detail(&shown.asking).unwrap().is_loaded(), "the rest still reads");
}

#[test]
fn a_thread_that_grew_too_large_loses_its_file() {
    let folder = Folder::new();
    let (mut app, _, shown) = filled(&folder);
    let path = folder.disk().thread_path(&shown.long);
    assert!(path.exists());
    let open = app.get_mut::<Store>().details.get_mut(&shown.long).unwrap();
    let item = json!({ "kind": "event", "sequence": 9_000_000, "event": { "threadId": "long",
        "type": "turn-item.updated", "occurredAt": Timestamp::now(), "payload": {
            "id": "huge", "threadId": "long", "type": "command_execution", "ordinal": 9_000_000,
            "output": "x".repeat(disk::THREAD_LIMIT) } } });
    open.detail.apply(DetailEvent::read(item).unwrap());
    save_later(&mut app, Key::Thread(shown.long));
    flush(&mut app);
    assert!(!path.exists());
}

#[test]
fn the_threads_saved_longest_ago_make_room() {
    let folder = Folder::new();
    let (app, _, shown) = filled(&folder);
    let disk = folder.disk();
    let (long, asking) = (disk.thread_path(&shown.long), disk.thread_path(&shown.asking));
    let old = SystemTime::now() - Duration::from_secs(60);
    fs::File::options().write(true).open(&long).unwrap().set_modified(old).unwrap();
    let room = fs::metadata(&asking).unwrap().len() + 1;
    let copy = app.get::<Store>().detail(&shown.asking).unwrap().to_saved(disk::THREAD_LIMIT);
    disk.with_threads_limit(room).save_thread(&shown.asking, copy.as_ref());
    assert!(!long.exists() && asking.exists());
}

#[test]
fn older_pages_are_left_out() {
    let folder = Folder::new();
    let (mut app, _) = started(&folder);
    let thread = ThreadRef { environment: "local".into(), thread: "t".into() };
    let row = |at: i64| {
        json!({ "visibility": "local", "sourceThreadId": "t", "item": { "id": format!("i{at}"),
            "threadId": "t", "type": "system_notice", "message": "", "ordinal": at } })
    };
    let snapshot = |from: i64, cursor: &str| {
        let rows: Vec<Value> = (from..6).map(row).collect();
        let answer = json!({ "kind": "snapshot", "snapshotSequence": 1, "hasMoreHistory": true,
            "historyCursor": cursor,
            "projection": { "thread": { "id": "t" }, "visibleTurnItems": rows } });
        DetailEvent::read(answer).unwrap()
    };
    open_thread(&mut app, &thread);
    let detail = &mut app.get_mut::<Store>().details.get_mut(&thread).unwrap().detail;
    // The second window begins later, so the rows before it stay on screen.
    detail.apply(snapshot(0, "before 0"));
    detail.apply(snapshot(3, "before 3"));
    assert_eq!((detail.rows().len(), detail.cursor().unwrap().as_ref()), (6, "before 0"));
    let copy = sorted(detail);
    assert_eq!(copy["historyCursor"], "before 3");
    assert_eq!(copy["projection"]["visibleTurnItems"].as_array().unwrap().len(), 3);
    assert_eq!(copy["projection"]["turnItems"], json!([]));
}

#[test]
fn a_removed_machine_and_a_deleted_thread_lose_their_files() {
    let folder = Folder::new();
    let (mut app, mut tx, shown) = filled(&folder);
    let disk = folder.disk();
    let environment = shown.long.environment.clone();
    let late = disk.lists().next().unwrap();

    let gone = json!({ "kind": "thread.removed", "sequence": 9_000_000, "threadId": "long" });
    let shell = app.get_mut::<Store>().environments.get_mut(&environment).unwrap();
    shell.apply(ShellEvent::read(gone));
    save_later(&mut app, Key::List(environment.clone()));
    save_later(&mut app, Key::Thread(shown.long.clone()));
    flush(&mut app);
    assert!(!disk.thread_path(&shown.long).exists() && disk.thread_path(&shown.asking).exists());

    // Losing the connection keeps everything; removing the machine does not.
    app.emit(&mut tx, Disconnected(environment.clone()));
    flush(&mut app);
    assert!(disk.list_path(&environment).exists());
    forget_environment(&mut app, &mut tx, &environment);
    flush(&mut app);
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    show_list(&mut app, &mut tx, late);
    assert!(app.get::<Store>().shells().next().is_none(), "it was read before the removal");
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_the_files_and_ids_cannot_leave_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let disk = folder.disk();
    let thread = disk.thread_path(&shown.long);
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&thread), mode(&disk.list_path(fixtures::ENVIRONMENT))), (0o600, 0o600));
    assert_eq!((mode(thread.parent().unwrap()), mode(&folder.0)), (0o700, 0o700));
    let odd = ThreadRef { environment: "..".into(), thread: "../A/b".into() };
    let path = disk.thread_path(&odd);
    assert_eq!(path, folder.0.join("%2e%2e/threads/%2e%2e%2f%41%2fb.json"));
}

#[test]
#[ignore = "performance measurement"]
fn bench_saved_sidebar() {
    let folder = Folder::new();
    let disk = folder.disk();
    let path = disk.list_path("local");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = std::io::BufWriter::new(fs::File::create(&path).unwrap());
    use std::io::Write;
    writer.write_all(br#"{"version":1,"environment":"local","name":"Local","event":{"kind":"snapshot","snapshot":{"snapshotSequence":1,"projects":[],"threads":["#).unwrap();
    for i in 0..10_000 {
        if i > 0 {
            writer.write_all(b",").unwrap();
        }
        let thread = Thread {
            id: format!("thread-{i}").into(),
            title: format!("Reading the notes {i}"),
            project_id: "demo".into(),
            ..Thread::default()
        };
        let mut row = serde_json::to_value(thread).unwrap();
        row.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        serde_json::to_writer(&mut writer, &row).unwrap();
    }
    writer.write_all(b"]}}}").unwrap();
    drop(writer);
    let start = std::time::Instant::now();
    let mut shell = Shell::default();
    shell.apply([disk.lists().next().unwrap().event]);
    eprintln!("{} bytes/thread, restored in {:?}", size_of::<Thread>(), start.elapsed());
    assert_eq!(shell.threads().len(), 10_000);
}

#[test]
fn pending_changes_survive_restart_and_undo_without_a_server() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    let issue = ThreadRef { environment: shown.long.environment.clone(), thread: "issue".into() };
    let plan = ThreadRef { environment: shown.long.environment.clone(), thread: "plan".into() };
    let until = Timestamp(Timestamp::now().0 + 600_000);
    settle(&mut app, &mut tx, &issue, |_, _, result| result.unwrap());
    snooze(&mut app, &mut tx, &plan, until, |_, _, result| result.unwrap());
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    let store = app.get::<Store>();
    let row = store.thread(&issue).unwrap();
    assert!(row.pending_triage && row.is_settled());
    let row = store.thread(&plan).unwrap();
    assert!(row.pending_triage);
    assert_eq!(row.snoozed_until, Some(until));
    unsettle(&mut app, &mut tx, &issue, |_, _, result| result.unwrap());
    unsnooze(&mut app, &mut tx, &plan, |_, _, result| result.unwrap());
    let (app, _) = restarted(&folder, &shown.long);
    for target in [&issue, &plan] {
        let row = app.get::<Store>().thread(target).unwrap();
        assert!(!row.pending_triage);
        assert!(!row.is_settled());
        assert!(row.snoozed_until.is_none());
    }
}

#[test]
fn a_new_run_on_the_host_supersedes_a_saved_settle() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    let target = ThreadRef { environment: shown.long.environment.clone(), thread: "issue".into() };
    settle(&mut app, &mut tx, &target, |_, _, result| result.unwrap());
    let shell = app.get_mut::<Store>().environments.get_mut(&target.environment).unwrap();
    let thread = json!({"id":"issue","projectId":"field-notes","latestRunId":"new-run"});
    let list = json!({"kind":"snapshot","snapshot":{"snapshotSequence":12,"projects":[],"threads":[thread]}});
    shell.apply(ShellEvent::read(list));
    shell.apply([ShellEvent::Synchronized(0, None)]);
    crate::commands::triage::replay(&mut app, &mut tx, &target.environment);
    let row = app.get::<Store>().thread(&target).unwrap();
    assert!(!row.pending_triage && !row.is_settled());
    assert_eq!(row.latest_run_id.as_deref(), Some("new-run"));
    let (app, _) = restarted(&folder, &shown.long);
    assert!(!app.get::<Store>().thread(&target).unwrap().pending_triage);
}

#[test]
fn failed_write_keeps_the_previous_snooze() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    let target = ThreadRef { environment: shown.long.environment.clone(), thread: "plan".into() };
    let until = Timestamp(Timestamp::now().0 + 600_000);
    snooze(&mut app, &mut tx, &target, until, |_, _, result| result.unwrap());
    // Make the next atomic replacement fail, including under a privileged test runner.
    fs::create_dir(folder.0.join("pending.tmp")).unwrap();
    settle(&mut app, &mut tx, &target, |_, _, result| assert!(result.is_err()));
    let (next, _) = restarted(&folder, &shown.long);
    for state in [&app, &next] {
        let row = state.get::<Store>().thread(&target).unwrap();
        assert!(row.pending_triage && !row.is_settled());
        assert_eq!(row.snoozed_until, Some(until));
    }
}

#[test]
fn replay_waits_for_sync_and_rechecks_the_thread_before_sending() {
    let folder = Folder::new();
    let (mut app, mut tx, shown) = filled(&folder);
    let target = ThreadRef { environment: shown.long.environment, thread: "issue".into() };
    settle(&mut app, &mut tx, &target, |_, _, result| result.unwrap());
    let pending = || {
        serde_json::from_slice::<Value>(&fs::read(folder.0.join("pending.json")).unwrap()).unwrap()
    };
    let command = Id::from(pending()[0]["command"].as_str().unwrap());
    let check = |app: &App| crate::commands::triage::check_replay(app, &command);
    assert_eq!(check(&app), Err(RpcError::Interrupted));
    let shell = app.get_mut::<Store>().environments.get_mut(&target.environment).unwrap();
    shell.apply([ShellEvent::Synchronized(0, None)]);
    assert_eq!(check(&app), Ok(()));

    // No socket is attached. An interrupted retry must keep the same command ID.
    crate::commands::triage::replay(&mut app, &mut tx, &target.environment);
    assert_eq!(pending()[0]["attempted"], true);
    assert_eq!(pending()[0]["command"], &*command);
    assert!(app.get::<Store>().thread(&target).unwrap().pending_triage);

    // A newer pin just ahead of the replay has succeeded, but its row is still in transit.
    let shell = app.get_mut::<Store>().environments.get_mut(&target.environment).unwrap();
    let pin = next_revision();
    shell.show(pin, target.thread.clone(), |row, now, _| row.pinned_at = Some(now));
    shell.settled(pin, Some(shell.sequence() + 1));
    assert!(matches!(check(&app), Err(RpcError::Failed(_))));
    crate::live::disconnected(&mut app, &target.environment);
    assert_eq!(check(&app), Err(RpcError::Interrupted));

    let shell = app.get_mut::<Store>().environments.get_mut(&target.environment).unwrap();
    let snapshot = shell.to_saved().into_event();
    shell.apply([snapshot, ShellEvent::Cursor(shell.sequence() + 1)]);
    assert_eq!(check(&app), Err(RpcError::Interrupted));
    fixtures::patch(&mut app, &mut tx, "issue", json!({"projectId": "replacement"}));
    let shell = app.get_mut::<Store>().environments.get_mut(&target.environment).unwrap();
    shell.apply([ShellEvent::Synchronized(0, None)]);
    assert!(matches!(check(&app), Err(RpcError::Failed(_))));
    crate::commands::triage::replay(&mut app, &mut tx, &target.environment);
    assert!(!app.get::<Store>().thread(&target).unwrap().pending_triage);
}

#[test]
fn unreadable_outbox_is_not_overwritten_by_the_next_change() {
    let folder = Folder::new();
    let (_, _, shown) = filled(&folder);
    let file = folder.0.join("pending.json");
    fs::write(&file, b"[{").unwrap();
    let (mut app, mut tx) = restarted(&folder, &shown.long);
    let target = ThreadRef { environment: shown.long.environment, thread: "issue".into() };
    settle(&mut app, &mut tx, &target, |_, _, result| assert!(result.is_err()));
    assert_eq!(fs::read(file).unwrap(), b"[{");
    assert!(!app.get::<Store>().thread(&target).unwrap().pending_triage);
}
