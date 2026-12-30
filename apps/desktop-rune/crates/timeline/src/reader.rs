//! The open conversation has a silent first frame. Only changes to a live turn are spoken.

use std::time::{Duration, Instant};

use rune::{LiveRegion, Tx};
use t3_core::{App, ChatPane, ThreadRef};
use t3_prefs::{
    client::{self, ScreenReaderAnnouncements as Level},
    t,
};
use t3_store::{DetailState, Id, ItemBody, Status, Store, ThreadDetail};

use crate::state::Timeline;

#[derive(Default)]
pub(crate) struct Reader {
    previous: Option<Turn>,
    settled: Option<Id>,
    quiet_until: Option<Instant>,
    waiting: bool,
}

#[derive(Default)]
struct Turn {
    run: Option<Id>,
    status: Status,
    label: Option<&'static str>,
    request: Option<Id>,
    level: Level,
    tail: Option<i64>,
    unfinished: Option<Id>,
    step: Option<String>,
}

impl Turn {
    fn change(&self, old: &Self) -> Option<&'static str> {
        if let Some(label) = self.label {
            if label == "Working" {
                return (old.label.is_none() || old.run != self.run).then_some(label);
            }
            return (old.label != self.label || old.request != self.request).then_some(label);
        }
        if old.label.is_none() || self.run != old.run {
            return None;
        }
        match self.status {
            Status::Completed => Some("Done"),
            Status::Failed => Some("Failed"),
            Status::Interrupted | Status::Cancelled => Some("Stopped"),
            _ => None,
        }
    }
}

impl Reader {
    fn observe(&mut self, turn: Turn) -> Option<&'static str> {
        let mut change = self.previous.as_ref().and_then(|old| turn.change(old));
        // A child can ask for approval after this run finished. Answering it must
        // not announce the parent's ending again, even if we opened on that request.
        if turn.status.is_terminal() && (turn.label.is_none() || self.previous.is_none()) {
            if turn.run.is_some() && turn.run == self.settled {
                change = None;
            }
            self.settled = turn.run.clone();
        }
        self.previous = Some(turn);
        change
    }
}

pub(crate) fn refresh(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    let pane = ChatPane::Main;
    let store = app.get::<Store>();
    let Some((shell, detail)) = store.thread(thread).zip(store.detail(thread)) else {
        pane.get_mut::<Timeline>(app).reader = Reader::default();
        return;
    };
    if !app.is_front()
        || app.is_elsewhere()
        || detail.state != DetailState::Live
        || store.has_preview(thread)
        || store.shell(&thread.environment).is_none_or(|machine| machine.is_stale())
    {
        pane.get_mut::<Timeline>(app).reader = Reader::default();
        return;
    }
    let mut run = shell.active_run_id.as_ref().or(shell.latest_run_id.as_ref());
    let mut status = shell.activity_run_status.unwrap_or(shell.status);
    // The shell and the transcript travel separately. Never replay a cached turn as new.
    if let Some(id) = run
        && detail.run(id).is_none_or(|seen| seen.status != status)
    {
        let reader = &mut pane.get_mut::<Timeline>(app).reader;
        if reader.waiting {
            reader.waiting = false;
            if let Some(turn) = &mut reader.previous {
                turn.step = None;
            }
        }
        return;
    }
    // A queued follow-up cancelled before it started is not the turn that just ended.
    if status == Status::Cancelled
        && shell.latest_run_started_at.is_none()
        && let Some(last) = detail.runs.iter().rev().find(|run| run.started_at.is_some())
    {
        run = Some(&last.id);
        status = last.status;
    }
    let level = client::settings(app).screen_reader_announcements;
    let mut turn = Turn {
        run: run.cloned(),
        status,
        label: store.status(thread).turn_label(shell),
        request: shell.pending_runtime_request.as_ref().map(|r| r.id.clone()),
        level,
        tail: detail.rows().last().and_then(|row| detail.item(&row.item)).map(|item| item.ordinal),
        unfinished: None,
        step: None,
    };
    let previous = pane.get::<Timeline>(app).reader.previous.as_ref();
    let mut words = Vec::new();
    if level != Level::Status && turn.label.is_some() {
        let old = previous.filter(|old| old.level == level);
        words = messages(app, thread, detail, &mut turn, old);
    }
    let new_step = turn.step.is_some()
        && previous.is_some_and(|old| old.level == level && old.step != turn.step);
    let reader = &mut pane.get_mut::<Timeline>(app).reader;
    if turn.step.is_none() || reader.previous.as_ref().is_none_or(|old| old.level != level) {
        reader.waiting = false;
    }
    if let Some(label) = reader.observe(turn) {
        words.push(t(app, label, &[]));
    }
    let reader = &mut pane.get_mut::<Timeline>(app).reader;
    let now = Instant::now();
    if !words.is_empty() {
        let text = words.join(" ");
        let delay = (text.chars().count() as u64 * 50).clamp(2000, 15000);
        reader.quiet_until = Some(now + Duration::from_millis(delay));
        tx.announce(text, LiveRegion::Polite);
    }
    if new_step && !reader.waiting {
        reader.waiting = true;
        speak_step(app, tx, thread);
    }
}

// Keep only the newest step while a message is being read.
fn speak_step(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    let can_speak = app.is_front()
        && !app.is_elsewhere()
        && client::settings(app).screen_reader_announcements == Level::Everything;
    let timeline = ChatPane::Main.get_mut::<Timeline>(app);
    if timeline.open.as_ref() != Some(thread) || !timeline.reader.waiting {
        return;
    }
    let reader = &mut timeline.reader;
    if !can_speak {
        reader.waiting = false;
        return;
    }
    let now = Instant::now();
    if let Some(until) = reader.quiet_until.filter(|until| *until > now) {
        let thread = thread.clone();
        t3_ui::after(app, until - now, move |app, tx| speak_step(app, tx, &thread));
    } else if let Some(step) = reader.previous.as_ref().and_then(|turn| turn.step.as_ref()) {
        reader.waiting = false;
        tx.announce(step, LiveRegion::Polite);
        reader.quiet_until = Some(now + Duration::from_secs(2));
    }
}

// A reply is a progress message only once the agent continues past it. Stop at the
// previous tail so loading older history cannot announce old messages.
fn messages(
    app: &App,
    thread: &ThreadRef,
    detail: &ThreadDetail,
    turn: &mut Turn,
    old: Option<&Turn>,
) -> Vec<String> {
    let mut words = Vec::new();
    let mut continued = false;
    let tail = old.and_then(|old| old.tail);
    let unfinished = old.and_then(|old| old.unfinished.as_ref());
    for row in detail.rows().iter().rev() {
        let Some(item) = detail.item(&row.item) else { continue };
        if item.run_id != turn.run {
            break;
        }
        let fresh = tail.is_some_and(|tail| item.ordinal > tail);
        if let ItemBody::AssistantMessage(body) = &item.body {
            if !continued || body.streaming {
                turn.unfinished.get_or_insert_with(|| item.id.clone());
            } else if (fresh || unfinished == Some(&item.id)) && item.status == Status::Completed {
                let cut = body.text.chars().take(2000).collect::<String>();
                let mut text = t3_markdown::plain_text(&cut);
                if cut.len() < body.text.len() {
                    text.push(' ');
                    text.push_str(&t(app, "More in the thread.", &[]));
                }
                if !text.is_empty() {
                    words.push(format!("T3 Code: {text}"));
                }
            }
            continued = true;
        } else if t3_timeline_work::is_work(item) {
            if !continued && turn.level == Level::Everything && turn.label == Some("Working") {
                turn.step = t3_timeline_work::spoken_step(app, thread, item);
            }
            continued = true;
        } else if matches!(
            item.body,
            ItemBody::ProposedPlan(_)
                | ItemBody::ApprovalRequest(_)
                | ItemBody::UserInputRequest(_)
        ) {
            continued = true;
        }
        if continued && !fresh && unfinished.is_none_or(|id| id == &item.id) {
            break;
        }
    }
    words.reverse();
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_repeat_only_for_new_questions_and_resuming_is_not_a_new_turn() {
        let mut turn = Turn {
            run: Some("a".into()),
            label: Some("Working"),
            status: Status::Running,
            ..Turn::default()
        };
        assert_eq!(turn.change(&Turn::default()), Some("Working"));
        let ask = Turn {
            run: turn.run.clone(),
            request: Some("x".into()),
            label: Some("Needs approval"),
            ..Turn::default()
        };
        assert_eq!(ask.change(&turn), Some("Needs approval"));
        assert_eq!(ask.change(&ask), None);
        assert_eq!(turn.change(&ask), None);
        let next = Turn {
            request: Some("z".into()),
            label: ask.label,
            run: ask.run.clone(),
            ..Turn::default()
        };
        assert_eq!(next.change(&ask), Some("Needs approval"));
        turn.run = Some("b".into());
        assert_eq!(turn.change(&ask), Some("Working"));
    }

    #[test]
    fn a_message_is_spoken_when_work_continues_but_never_on_open_or_again() {
        let mut app = App::default();
        t3_store::register(&mut app);
        let key = t3_store::fixtures::fill(&mut app).asking;
        let detail = app.get::<Store>().detail(&key).unwrap();
        let latest = detail.rows().last().unwrap();
        let mut turn = Turn {
            level: Level::Messages,
            run: detail.item(&latest.item).unwrap().run_id.clone(),
            tail: Some(detail.item(&latest.item).unwrap().ordinal),
            ..Turn::default()
        };
        assert!(messages(&app, &key, detail, &mut turn, None).is_empty());
        let before = Turn { tail: Some(0), ..Turn::default() };
        let heard = messages(&app, &key, detail, &mut turn, Some(&before));
        assert_eq!(heard.len(), 1);
        assert!(heard[0].starts_with("T3 Code: The cookie code"));
        let mut again = Turn { run: turn.run.clone(), ..Turn::default() };
        assert!(messages(&app, &key, detail, &mut again, Some(&turn)).is_empty());
    }

    #[test]
    fn a_late_request_does_not_repeat_a_finished_turn() {
        let frame =
            |status, label| Turn { run: Some("parent".into()), status, label, ..Turn::default() };
        let mut reader = Reader::default();
        let working = || frame(Status::Running, Some("Working"));
        let done = || frame(Status::Completed, None);
        let request = || frame(Status::Completed, Some("Needs approval"));
        assert_eq!(reader.observe(working()), None);
        assert_eq!(reader.observe(working()), None);
        assert_eq!(reader.observe(done()), Some("Done"));
        assert_eq!(reader.observe(request()), Some("Needs approval"));
        assert_eq!(reader.observe(done()), None);

        let mut reopened = Reader::default();
        assert_eq!(reopened.observe(request()), None);
        assert_eq!(reopened.observe(done()), None);
    }

    #[test]
    fn the_title_loses_the_active_label_even_with_a_guest_message_waiting() {
        let mut app = App::default();
        let mut tx = Tx::default();
        t3_store::register(&mut app);
        let key = t3_store::fixtures::fill(&mut app).long;
        let label = |app: &App| {
            let store = app.get::<Store>();
            store.status(&key).turn_label(store.thread(&key).unwrap())
        };
        let patch = |app: &mut App, tx: &mut Tx, fields| {
            t3_store::fixtures::patch(app, tx, &key.thread, fields);
        };
        patch(&mut app, &mut tx, serde_json::json!({"pendingGuestMessageCount": 1}));
        assert_eq!(label(&app), Some("Working"));
        patch(
            &mut app,
            &mut tx,
            serde_json::json!({
                "activeRunId": null, "activityRunStatus": null, "status": "completed"
            }),
        );
        assert_eq!(label(&app), None);
    }

    #[test]
    fn only_the_observed_run_can_finish_once() {
        let active = Turn { run: Some("a".into()), label: Some("Working"), ..Turn::default() };
        for (status, words) in [
            (Status::Completed, "Done"),
            (Status::Interrupted, "Stopped"),
            (Status::Failed, "Failed"),
        ] {
            let mut end = Turn { run: active.run.clone(), status, ..Turn::default() };
            assert_eq!(end.change(&active), Some(words));
            assert_eq!(end.change(&end), None);
            end.run = Some("old".into());
            assert_eq!(end.change(&active), None);
        }
    }
}
