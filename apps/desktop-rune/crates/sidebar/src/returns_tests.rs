use super::*;
use serde_json::json;
use t3_core::Route;
use t3_store::fixtures::{self, patch};

fn target(thread: &str) -> ThreadRef {
    ThreadRef { environment: fixtures::ENVIRONMENT.into(), thread: thread.into() }
}

fn running() -> (App, Returns, Timestamp) {
    let mut app = App::default();
    t3_store::register(&mut app);
    fixtures::fill(&mut app);
    let now = Timestamp::now();
    for id in ["plan", "issue"] {
        let start = json!({"status": "running", "latestRunCompletedAt": null});
        patch(&mut app, &mut Tx::default(), id, start);
    }
    let mut returns = Returns::default();
    returns.observe(&app, &fixtures::ENVIRONMENT.into(), now);
    (app, returns, now)
}

#[test]
fn each_unread_result_gets_five_seconds_after_its_own_return() {
    let (mut app, mut returns, now) = running();
    let (first, second) = (target("plan"), target("issue"));
    for (id, at) in [(&first, now), (&second, now.plus(1000))] {
        let finish = json!({"status": "completed", "latestRunCompletedAt": at});
        patch(&mut app, &mut Tx::default(), &id.thread, finish);
        returns.observe(&app, &id.environment, at);
        assert!(returns.is_waiting(id, at.plus(1999)));
        assert_eq!(returns.done_until(id, at.plus(1999)), None);
        assert!(!returns.is_waiting(id, at.plus(2000)));
        assert_eq!(returns.done_until(id, at.plus(2000)), Some(at.plus(7000)));
    }
    assert_eq!(returns.done_until(&first, now.plus(7000)), None);
    assert_eq!(returns.done_until(&second, now.plus(7000)), Some(now.plus(8000)));
    returns.opened(&second);
    assert_eq!(returns.done_until(&second, now.plus(7000)), None);
}

#[test]
fn a_chained_run_or_waiting_parent_cannot_announce_an_earlier_result() {
    let (mut app, mut returns, now) = running();
    let id = target("plan");
    let mut change = |ms, fields| {
        patch(&mut app, &mut Tx::default(), &id.thread, fields);
        returns.observe(&app, &id.environment, now.plus(ms));
        returns.done_until(&id, now.plus(ms + GRACE))
    };
    let finished = json!({"status": "completed", "latestRunCompletedAt": now});
    assert!(change(0, finished).is_some());
    let next = json!({"status": "running", "latestRunId": "next"});
    assert_eq!(change(500, next), None);
    let waiting = json!({
        "status": "completed", "latestRunCompletedAt": now.plus(1000),
        "pendingBackgroundTasks": [{"kind": "subagent", "taskId": "child"}]
    });
    assert_eq!(change(1000, waiting), None);
    let cleared = STALE + 2_000;
    assert_eq!(
        change(cleared, json!({"pendingBackgroundTasks": []})),
        Some(now.plus(cleared + GRACE + DONE))
    );
    let restart = json!({"status": "running", "latestRunId": "more"});
    assert_eq!(change(cleared + 2500, restart), None);
}

#[test]
fn only_a_live_unread_success_announces_done() {
    let id = target("plan");
    let now = Timestamp::now();
    let input = json!({"id": "ask", "kind": "user_input", "createdAt": now, "blocking": true});
    for fields in [
        json!({"lastVisitedAt": now}),
        json!({"status": "failed"}),
        json!({"pendingRuntimeRequest": input}),
        json!({"latestRunCompletedAt": now.plus(-STALE - 1)}),
        json!({"latestRunQuiet": true, "lastResultAt": now.plus(-1000)}),
        json!({"latestRunId": "another"}),
    ] {
        let (mut app, mut returns, _) = running();
        let mut result = json!({"status": "completed", "latestRunCompletedAt": now});
        for (key, value) in fields.as_object().unwrap() {
            result[key] = value.clone();
        }
        patch(&mut app, &mut Tx::default(), &id.thread, result);
        returns.observe(&app, &id.environment, now);
        assert_eq!(returns.done_until(&id, now.plus(GRACE)), None, "{fields}");
    }
}

#[test]
fn watched_or_reconnected_results_stay_quiet() {
    let id = target("plan");
    for watching in [true, false] {
        let (mut app, mut returns, now) = running();
        if watching {
            app.route = Route::Thread(id.clone());
        } else {
            app.emit(&mut Tx::default(), t3_core::intent::Disconnected(id.environment.clone()));
            returns.observe(&app, &id.environment, now);
            fixtures::fill(&mut app);
            assert!(!app.get::<Store>().shell(&id.environment).unwrap().is_stale());
        }
        let result = json!({"status": "completed", "latestRunCompletedAt": now});
        patch(&mut app, &mut Tx::default(), &id.thread, result);
        returns.observe(&app, &id.environment, now);
        assert_eq!(returns.done_until(&id, now.plus(GRACE)), None);
    }
}

#[test]
fn a_disconnected_wait_stays_in_working_without_announcing_a_stale_result() {
    let (mut app, mut returns, now) = running();
    let id = target("plan");
    let waiting = json!({
        "status": "completed", "latestRunCompletedAt": now,
        "pendingBackgroundTasks": [{"kind": "subagent", "taskId": "child"}]
    });
    patch(&mut app, &mut Tx::default(), &id.thread, waiting);
    returns.observe(&app, &id.environment, now);
    app.emit(&mut Tx::default(), t3_core::intent::Disconnected(id.environment.clone()));
    returns.observe(&app, &id.environment, now);
    let shell = app.get::<Store>().shell(&id.environment).unwrap();
    let thread = shell.thread(&id.thread).unwrap();
    assert_eq!(shell.status(thread), ThreadStatus::Offline);
    assert!(is_at_work(shell, thread));

    fixtures::fill(&mut app);
    let result = json!({"status": "completed", "latestRunCompletedAt": now});
    patch(&mut app, &mut Tx::default(), &id.thread, result);
    let reconnect = now.plus(STALE + 1);
    returns.observe(&app, &id.environment, reconnect);
    assert!(!returns.is_waiting(&id, reconnect));
    assert_eq!(returns.done_until(&id, reconnect.plus(GRACE)), None);
}
