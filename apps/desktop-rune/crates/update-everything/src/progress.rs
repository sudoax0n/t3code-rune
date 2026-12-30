//! How far a run is: what each machine still waits for, and what comes next.

use std::collections::BTreeSet;

use t3_core::EnvironmentId;
use t3_server_updates::Stage;

const SLOW_AFTER_MS: i64 = 3 * 60 * 1000;

/// This app's own part in a run.
#[derive(Clone, Debug, PartialEq)]
pub enum Local {
    /// It stays as it is.
    None,
    /// Only the version confirmed in the dialog.
    Downloading(String),
    /// Downloaded, and installed once the servers no longer need this app.
    Ready(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Updating,
    /// This app restarts at this time, in Unix milliseconds, unless the person says later.
    Countdown(i64),
    Installing,
}

/// One machine in a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: EnvironmentId,
    pub label: String,
    /// Its providers are still being updated. Its server waits for that.
    pub providers: bool,
    /// Its server is still to be updated, or that failed.
    pub server: bool,
    pub started_at: i64,
    pub result: Option<Result<(), String>>,
    pub provider_failure: Option<String>,
}

/// What the notice at the end says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    pub servers: usize,
    pub providers: BTreeSet<String>,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub id: u64,
    pub local: Local,
    pub phase: Phase,
    pub rows: Vec<Row>,
    pub tally: Tally,
    pub is_reported: bool,
    pub is_ticking: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    CountDown,
    /// Every machine is settled and this app stays open.
    Report,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Providers,
    Waiting,
    Downloading,
    Restarting,
    Done,
    Failed,
}

impl Status {
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Waiting | Self::Done | Self::Failed)
    }
}

/// What the line in the sidebar says.
#[derive(Clone, Debug, PartialEq)]
pub enum Capsule {
    Countdown(i64),
    Installing,
    /// The machine that has kept the run waiting longest.
    Slow {
        label: String,
        status: Status,
        elapsed: i64,
    },
    Progress {
        done: usize,
        total: usize,
    },
    Downloading,
    Failed {
        labels: Vec<String>,
        can_retry: bool,
    },
}

impl Row {
    /// Takes how the providers of this machine ended. A server that is still to come goes on
    /// whatever that was.
    pub fn finish_providers(&mut self, failure: Option<String>) {
        self.providers = false;
        if self.server {
            self.provider_failure = failure;
        } else {
            self.result = Some(failure.map_or(Ok(()), Err));
        }
    }

    pub fn finish_server(&mut self, result: Result<(), String>) {
        self.server = result.is_err();
        let provider_failure = || self.provider_failure.clone().map_or(Ok(()), Err);
        self.result = Some(result.and_then(|()| provider_failure()));
    }

    pub fn status(&self, stage: Option<Stage>) -> Status {
        match (&self.result, stage) {
            (Some(Ok(())), _) => Status::Done,
            (Some(Err(_)), _) => Status::Failed,
            _ if self.providers => Status::Providers,
            (None, Some(Stage::Downloading)) => Status::Downloading,
            (None, Some(Stage::Restarting)) => Status::Restarting,
            (None, None) => Status::Waiting,
        }
    }

    /// Only a server is tried again. Its providers are offered anew.
    pub fn can_retry(&self) -> bool {
        self.server && matches!(self.result, Some(Err(_)))
    }
}

impl Run {
    pub fn new(id: u64, local: Local, rows: Vec<Row>) -> Self {
        Self {
            id,
            local,
            phase: Phase::Updating,
            rows,
            tally: Tally::default(),
            is_reported: false,
            is_ticking: false,
        }
    }

    /// `has_left` tells whether a server is restarting on its own, so this app may go too.
    pub fn next(&self, has_left: impl Fn(&str) -> bool) -> Step {
        if self.phase != Phase::Updating {
            return Step::Wait;
        }
        let mut open = self.rows.iter().filter(|row| row.result.is_none());
        match self.local {
            Local::Downloading(_) => Step::Wait,
            Local::Ready(_) if open.all(|row| !row.providers && has_left(&row.id)) => {
                Step::CountDown
            }
            Local::None if !self.is_reported && open.next().is_none() => Step::Report,
            _ => Step::Wait,
        }
    }

    /// Whether nothing is left to show.
    pub fn is_over(&self) -> bool {
        self.phase == Phase::Updating
            && self.local == Local::None
            && self.rows.iter().all(|row| row.result == Some(Ok(())))
    }

    pub fn capsule(&self, stage: impl Fn(&str) -> Option<Stage>, now: i64) -> Capsule {
        match self.phase {
            Phase::Countdown(at) => return Capsule::Countdown(seconds_until(at, now)),
            Phase::Installing => return Capsule::Installing,
            Phase::Updating => {}
        }
        let status = |row: &Row| row.status(stage(&row.id));
        let active = self.rows.iter().filter(|row| status(row).is_active());
        let slowest = active.min_by_key(|row| row.started_at);
        if let Some(row) = slowest.filter(|row| now - row.started_at >= SLOW_AFTER_MS) {
            let elapsed = now - row.started_at;
            return Capsule::Slow { label: row.label.clone(), status: status(row), elapsed };
        }
        let done = self.rows.iter().filter(|row| status(row) == Status::Done).count();
        let progress = Capsule::Progress { done, total: self.rows.len() };
        if self.rows.iter().any(|row| row.result.is_none()) {
            return progress;
        }
        if matches!(self.local, Local::Downloading(_)) {
            return Capsule::Downloading;
        }
        let failed = || self.rows.iter().filter(|row| status(row) == Status::Failed);
        let labels: Vec<String> = failed().map(|row| row.label.clone()).collect();
        if labels.is_empty() {
            return progress;
        }
        Capsule::Failed { labels, can_retry: failed().any(Row::can_retry) }
    }
}

pub fn seconds_until(at: i64, now: i64) -> i64 {
    ((at - now).max(0) + 999) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, providers: bool, server: bool) -> Row {
        Row {
            id: id.into(),
            label: id.into(),
            providers,
            server,
            started_at: 0,
            result: None,
            provider_failure: None,
        }
    }

    #[test]
    fn this_app_restarts_once_every_server_can_do_without_it() {
        let ready = Local::Ready("0.3.0".into());
        let mut run = Run::new(
            1,
            Local::Downloading("0.3.0".into()),
            vec![row("a", true, true), row("b", false, true)],
        );
        assert_eq!(run.next(|_| true), Step::Wait, "the download is still running");
        run.local = ready;
        assert_eq!(run.next(|_| true), Step::Wait, "a's server has not even started");
        run.rows[0].finish_providers(None);
        assert_eq!(run.next(|id| id == "b"), Step::Wait);
        assert_eq!(run.next(|_| true), Step::CountDown);

        // "Later" leaves the app as it is, and the run ends with its servers.
        run.phase = Phase::Countdown(5000);
        assert_eq!(run.next(|_| true), Step::Wait);
        (run.phase, run.local) = (Phase::Updating, Local::None);
        assert_eq!(run.next(|_| true), Step::Wait);
        run.rows[0].finish_server(Ok(()));
        run.rows[1].finish_server(Err("No room left.".into()));
        assert_eq!(run.next(|_| false), Step::Report);
        run.is_reported = true;
        assert_eq!(run.next(|_| false), Step::Wait, "it is reported once");
        assert!(!run.is_over());
    }

    #[test]
    fn a_failed_server_does_not_keep_this_app_from_updating() {
        let mut run = Run::new(1, Local::Ready("0.3.0".into()), vec![row("a", false, true)]);
        run.rows[0].finish_server(Err("No room left.".into()));
        assert_eq!(run.next(|_| false), Step::CountDown);
    }

    #[test]
    fn a_provider_failure_shows_after_the_server_is_done() {
        let mut both = row("a", true, true);
        assert_eq!(both.status(None), Status::Providers);
        both.finish_providers(Some("Codex failed".into()));
        assert_eq!((both.status(None), both.result.clone()), (Status::Waiting, None));
        both.finish_server(Ok(()));
        assert_eq!(both.result, Some(Err("Codex failed".into())));
        assert!(!both.can_retry(), "the server is up to date");

        let mut only = row("b", true, false);
        only.finish_providers(None);
        assert_eq!(only.status(None), Status::Done);
    }

    #[test]
    fn the_line_names_what_holds_it_up_and_what_went_wrong() {
        let restarting = |_: &str| Some(Stage::Restarting);
        let mut run = Run::new(1, Local::None, vec![row("a", false, true), row("b", false, true)]);
        run.rows[1].finish_server(Ok(()));
        assert_eq!(run.capsule(restarting, 60_000), Capsule::Progress { done: 1, total: 2 });
        let slow =
            Capsule::Slow { label: "a".into(), status: Status::Restarting, elapsed: SLOW_AFTER_MS };
        assert_eq!(run.capsule(restarting, SLOW_AFTER_MS), slow);
        run.rows[0].finish_server(Err("No room left.".into()));
        let failed = Capsule::Failed { labels: vec!["a".into()], can_retry: true };
        assert_eq!(run.capsule(|_| None, SLOW_AFTER_MS), failed);
        run.phase = Phase::Countdown(5_000);
        assert_eq!(run.capsule(|_| None, 100), Capsule::Countdown(5));
        assert_eq!(run.capsule(|_| None, 5_100), Capsule::Countdown(0));
    }
}
