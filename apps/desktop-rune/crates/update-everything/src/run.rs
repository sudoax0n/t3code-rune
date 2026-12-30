//! One run over every machine: providers first, then each server, and this app last.

use std::time::Duration;

use rune::Tx;
use serde::{Deserialize, Serialize};
use t3_core::{App, EnvironmentId};
use t3_desktop::{UpdateChanged, UpdateStatus, install_update, prepare_update, updates};
use t3_prefs::{now_ms, t, ui_state};
use t3_server_updates::{self as server_updates, HandedOff, Moved, Progress, Stage, UpdateMoved};
use t3_settings_providers::{MachineUpdated, update_machine};
use t3_ui::{Toast, after, toast};

use crate::plan::{Counts, Part, Plan};
use crate::progress::{Local, Phase, Row, Run, Step, Tally};
use crate::{State, words};

const RESTART_AFTER_MS: i64 = 5_000;
const SECOND: Duration = Duration::from_secs(1);
/// How often the time a machine has taken is drawn anew.
const TICK: Duration = Duration::from_secs(30);

/// What a run leaves for the app that starts after the restart.
#[derive(Serialize, Deserialize)]
struct Saved {
    at: i64,
    version: String,
    servers: usize,
    providers: Vec<String>,
    failures: Vec<String>,
    waiting: Vec<(String, HandedOff)>,
}

const SAVED: &str = "updateEverything.result";
const SAVED_FOR_MS: i64 = 10 * 60 * 1000;

pub fn register(app: &mut App) {
    app.on::<MachineUpdated>(|app, tx, ended| {
        let Some(run) = run(app) else { return };
        run.tally.providers.extend(ended.updated.iter().cloned());
        run.tally.failures.extend(ended.failures.iter().cloned());
        finish_providers(app, tx, &ended.environment, ended.failures.first().cloned());
        advance(app, tx);
    });
    app.on::<UpdateMoved>(|app, tx, moved| {
        server_moved(app, tx, &moved.environment, &moved.to);
        advance(app, tx);
    });
    app.on::<UpdateChanged>(|app, tx, _| {
        local_moved(app, tx);
        advance(app, tx);
    });
    let Some(saved) = ui_state::get::<Saved>(app, SAVED) else { return };
    ui_state::remove(app, SAVED);
    if now_ms() - saved.at < SAVED_FOR_MS
        && let Some(handle) = app.handle.clone()
    {
        handle.update(move |app: &mut App, tx: &mut Tx| restarted(app, tx, saved));
    }
}

fn run(app: &mut App) -> Option<&mut Run> {
    app.get_mut::<State>().run.as_mut()
}

fn row<'a>(app: &'a mut App, id: &str) -> Option<&'a mut Row> {
    run(app)?.rows.iter_mut().find(|row| &*row.id == id)
}

pub fn stage(app: &App, id: &str) -> Option<Stage> {
    match server_updates::progress(app, id)? {
        Progress::Running(stage) => Some(stage),
        Progress::Failed(_) => None,
    }
}

fn set(app: &mut App, tx: &mut Tx, local: Local, rows: Vec<Row>) {
    let state = app.get_mut::<State>();
    state.runs += 1;
    state.run = Some(Run::new(state.runs, local, rows));
    tx.animated();
    tick(app);
}

/// Starts what the dialog showed. Only a press in it gets here.
pub fn begin(app: &mut App, tx: &mut Tx, plan: Plan) {
    if app.get::<State>().run.is_some() || plan.updated().next().is_none() {
        return;
    }
    let started_at = now_ms();
    let rows: Vec<Row> = plan
        .updated()
        .filter_map(|row| {
            let server = matches!(row.part, Some(Part::Server | Part::DesktopApp));
            let providers = !row.providers.is_empty();
            (server || providers).then_some(Row {
                id: row.id.clone()?,
                label: row.label.clone()?,
                providers,
                server,
                started_at,
                result: None,
                provider_failure: None,
            })
        })
        .collect();
    let starts: Vec<_> = rows.iter().map(|row| (row.id.clone(), row.providers)).collect();
    let local = plan.app.clone().map_or(Local::None, Local::Downloading);
    set(app, tx, local, rows);
    for (id, has_providers) in starts {
        if !has_providers {
            start_server(app, tx, &id);
        } else if !update_machine(app, &id) {
            finish_providers(app, tx, &id, None);
        }
    }
    if let Some(version) = plan.app {
        prepare_update(app, tx, &version);
        local_moved(app, tx);
    }
    advance(app, tx);
}

fn finish_providers(app: &mut App, tx: &mut Tx, id: &EnvironmentId, failure: Option<String>) {
    let Some(row) = row(app, id).filter(|row| row.providers) else { return };
    row.finish_providers(failure);
    if row.server {
        start_server(app, tx, id);
    }
}

fn start_server(app: &mut App, tx: &mut Tx, id: &EnvironmentId) {
    if let Some(row) = row(app, id) {
        row.started_at = now_ms();
    }
    if !server_updates::update_quietly(app, tx, id) {
        let words = t(app, "Could not start the update", &[]);
        server_moved(app, tx, id, &Moved::Failed(words));
    }
}

fn server_moved(app: &mut App, tx: &mut Tx, id: &EnvironmentId, to: &Moved) {
    let Some(row) = row(app, id).filter(|row| row.server && !row.providers) else { return };
    let label = row.label.clone();
    match to {
        Moved::Restarting => {}
        Moved::Done => row.finish_server(Ok(())),
        Moved::Failed(why) => row.finish_server(Err(why.clone())),
        Moved::Gone => {}
    }
    let Some(run) = run(app) else { return };
    match to {
        Moved::Restarting => {}
        Moved::Done => run.tally.servers += 1,
        Moved::Failed(why) => run.tally.failures.push(format!("{label}: {why}")),
        Moved::Gone => run.rows.retain(|row| row.id != *id),
    }
    tx.animated();
}

/// Follows the download and the install of this app's own update.
fn local_moved(app: &mut App, tx: &mut Tx) {
    let Some(run) = app.get::<State>().run.as_ref() else { return };
    let (status, reason) = (updates(app).status, updates(app).message.clone());
    let failed = match (run.phase, &run.local) {
        (Phase::Installing, _) if status != UpdateStatus::Installing => {
            ui_state::remove(app, SAVED);
            "Could not install update"
        }
        (Phase::Updating, Local::Downloading(version)) => {
            if updates(app).version.as_ref() != Some(version) {
                "The available update changed. Review the new version before updating."
            } else if status == UpdateStatus::Ready {
                let version = version.clone();
                if let Some(run) = self::run(app) {
                    run.local = Local::Ready(version);
                }
                return;
            } else if status == UpdateStatus::Downloading {
                return;
            } else {
                "Could not download update"
            }
        }
        _ => return,
    };
    let mut failure = t(app, failed, &[]);
    if let Some(reason) = reason {
        failure = format!("{failure}: {reason}");
    }
    let line = t(app, "This app: {failure}", &[("failure", failure.into())]);
    if let Some(run) = self::run(app) {
        (run.phase, run.local) = (Phase::Updating, Local::None);
        run.tally.failures.push(line);
    }
    tx.animated();
}

fn advance(app: &mut App, tx: &mut Tx) {
    let Some(run) = app.get::<State>().run.as_ref() else { return };
    match run.next(|id| stage(app, id) == Some(Stage::Restarting)) {
        Step::Wait => {}
        Step::CountDown => {
            let id = run.id;
            if let Some(run) = self::run(app) {
                run.phase = Phase::Countdown(now_ms() + RESTART_AFTER_MS);
            }
            tx.animated();
            count_down(app, id);
        }
        Step::Report => {
            let tally = run.tally.clone();
            if let Some(run) = self::run(app) {
                run.is_reported = true;
            }
            report(app, tx, &tally, false, &[]);
        }
    }
    close_if_over(app, tx);
}

fn close_if_over(app: &mut App, tx: &mut Tx) {
    let state = app.get_mut::<State>();
    if state.run.as_ref().is_some_and(Run::is_over) {
        state.run = None;
        tx.animated();
    }
}

fn count_down(app: &App, id: u64) {
    after(app, SECOND, move |app, tx| {
        let run = run(app).filter(|run| run.id == id);
        let Some(Phase::Countdown(at)) = run.map(|run| run.phase) else { return };
        tx.animated();
        if now_ms() >= at { install(app, tx) } else { count_down(app, id) }
    });
}

/// "Later": this app stays open, and its update stays on offer.
pub fn postpone(app: &mut App, tx: &mut Tx) {
    let Some(run) = run(app).filter(|run| matches!(run.phase, Phase::Countdown(_))) else { return };
    (run.phase, run.local) = (Phase::Updating, Local::None);
    tx.animated();
    advance(app, tx);
}

/// Restarts into the new version, and leaves word for the app that starts then. Drafts are saved
/// as on any other way out.
pub fn install(app: &mut App, tx: &mut Tx) {
    let (status, version) = (updates(app).status, updates(app).version.clone());
    let Some(run) = run(app) else { return };
    let Local::Ready(reviewed) = &run.local else { return };
    if status != UpdateStatus::Ready || version.as_ref() != Some(reviewed) {
        return postpone(app, tx);
    }
    let version = reviewed.clone();
    run.phase = Phase::Installing;
    let tally = run.tally.clone();
    let open: Vec<EnvironmentId> =
        run.rows.iter().filter(|row| row.result.is_none()).map(|row| row.id.clone()).collect();
    let waiting = open.into_iter().filter_map(|id| {
        let update = server_updates::handed_off(app, &id)?;
        Some((id.to_string(), update))
    });
    let saved = Saved {
        at: now_ms(),
        version,
        servers: tally.servers,
        providers: tally.providers.into_iter().collect(),
        failures: tally.failures,
        waiting: waiting.collect(),
    };
    ui_state::set(app, SAVED, &saved);
    tx.animated();
    install_update(app, tx);
    local_moved(app, tx);
    advance(app, tx);
}

/// Says how the run before the restart went, and follows the servers it left behind.
fn restarted(app: &mut App, tx: &mut Tx, saved: Saved) {
    let is_new = saved.version == updates(app).current;
    let tally = Tally {
        servers: saved.servers,
        providers: saved.providers.into_iter().collect(),
        failures: saved.failures,
    };
    let labels: Vec<String> = saved.waiting.iter().map(|(_, it)| it.label.clone()).collect();
    report(app, tx, &tally, is_new, &labels);
    if !is_new {
        let title = t(app, "Update did not apply", &[]);
        let args = [("current", updates(app).current.into()), ("version", (&saved.version).into())];
        let words =
            "T3 Code is still on {current}. Install {version} again from the update button.";
        toast(app, tx, Toast::error(title).description(t(app, words, &args)));
    }
    if saved.waiting.is_empty() {
        return;
    }
    let row = |(id, update): &(String, HandedOff)| Row {
        id: id.as_str().into(),
        label: update.label.clone(),
        providers: false,
        server: true,
        started_at: update.since,
        result: None,
        provider_failure: None,
    };
    set(app, tx, Local::None, saved.waiting.iter().map(row).collect());
    for (id, update) in saved.waiting {
        server_updates::resume(app, tx, &id.as_str().into(), update);
    }
}

fn report(app: &mut App, tx: &mut Tx, tally: &Tally, has_app: bool, restarting: &[String]) {
    let counts = Counts {
        app: has_app,
        servers: tally.servers,
        providers: tally.providers.len(),
        provider_machines: 1,
    };
    let updated = words::updated(counts).map(|source| words::sentence(app, source, counts));
    let restarting = (!restarting.is_empty()).then(|| {
        let words = "{count, plural, one {{machines} is still restarting.} other {{machines} are still restarting.}}";
        let machines = restarting.join(", ");
        t(app, words, &[("count", restarting.len().into()), ("machines", machines.into())])
    });
    let has_failed = !tally.failures.is_empty();
    let title = match updated {
        Some(updated) => updated,
        None if has_failed => t(app, "Update failed", &[]),
        None => return,
    };
    let lines: Vec<String> = tally.failures.iter().cloned().chain(restarting).collect();
    let mut notice = if has_failed { Toast::error(title) } else { Toast::success(title) };
    if !lines.is_empty() {
        notice = notice.description(lines.join("\n"));
    }
    toast(app, tx, notice);
}

/// Tries the servers that failed once more.
pub fn retry(app: &mut App, tx: &mut Tx) {
    let Some(run) = run(app) else { return };
    let failed: Vec<EnvironmentId> =
        run.rows.iter().filter(|row| row.can_retry()).map(|row| row.id.clone()).collect();
    for id in failed {
        let is_current =
            server_updates::has_version(app, &id) && server_updates::behind(app, &id).is_none();
        let Some(row) = row(app, &id) else { continue };
        row.result = None;
        if is_current {
            row.finish_server(Ok(()));
        } else {
            start_server(app, tx, &id);
        }
    }
    tx.animated();
    tick(app);
    close_if_over(app, tx);
}

pub fn dismiss(app: &mut App, tx: &mut Tx) {
    if let Some(run) = run(app) {
        run.rows.retain(|row| row.result.is_none());
        tx.animated();
    }
    close_if_over(app, tx);
}

/// Keeps the times on screen going while a machine is at work.
fn tick(app: &mut App) {
    let Some(run) = run(app).filter(|run| !run.is_ticking) else { return };
    run.is_ticking = true;
    let id = run.id;
    after(app, TICK, move |app, tx| {
        let Some(state) = app.get::<State>().run.as_ref().filter(|run| run.id == id) else {
            return;
        };
        let goes_on = state.rows.iter().any(|row| row.result.is_none());
        if let Some(run) = self::run(app) {
            run.is_ticking = false;
        }
        tx.animated();
        if goes_on {
            tick(app);
        }
    });
}

#[test]
fn a_different_release_cannot_trigger_the_restart_countdown() {
    let (mut app, tx) = (App::default(), &mut Tx::default());
    t3_desktop::register(&mut app);
    app.insert(State::default());
    set(&mut app, tx, Local::Downloading("0.1.15".into()), Vec::new());
    t3_desktop::pretend_update(&mut app, tx, UpdateStatus::Ready, "0.1.16", 100);
    local_moved(&mut app, tx);
    let run = run(&mut app).unwrap();
    assert_eq!(run.local, Local::None);
    assert_eq!(run.next(|_| false), Step::Report);
    assert_eq!(run.tally.failures.len(), 1);
}
