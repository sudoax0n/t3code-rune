//! What the long thread leaves behind once its turn is over, for the lines at its end.

use std::net::TcpListener;
use std::sync::mpsc;

use rune::Tx;
use serde_json::{Value, json};
use t3_core::{App, Environment, ThreadRef};
use t3_store::{ItemBody, Status, Store, fixtures};

pub fn shows(show: &str) -> bool {
    matches!(show, "command" | "works" | "you" | "asked" | "snoozed" | "settled" | "woke")
}

pub fn register(app: &mut App) {
    t3_branch::register(app);
    t3_queue::register(app);
    t3_requests::register(app);
    t3_composer::register(app);
}

/// A server that leaves Stop pending so that the line can show it.
pub fn connect(app: &mut App, thread: &ThreadRef) -> mpsc::Receiver<Value> {
    t3_settings_connections::set_demo_permissions(
        app,
        &thread.environment,
        &["orchestration:operate"],
    );
    let (sent, commands) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        while let Ok(message) = socket.read() {
            let tungstenite::Message::Text(frame) = message else { continue };
            let mut request: Value = serde_json::from_str(&frame).unwrap();
            if request["tag"] == "orchestration.subscribeThread"
                && std::env::var("SHOW").as_deref() == Ok("sync-error")
            {
                let reply = json!({ "_tag": "Exit", "requestId": request["id"],
                    "exit": { "_tag": "Failure", "cause": [
                        { "_tag": "Fail", "error": { "message": "Sync failed" } }
                    ] }
                });
                socket.send(tungstenite::Message::text(reply.to_string())).unwrap();
            }
            if request["tag"] == "orchestration.dispatchCommand" {
                if request["payload"]["type"] == "thread.pull-request.watch" {
                    let exit = json!({ "_tag": "Success", "value": {} });
                    let reply = json!({ "_tag": "Exit", "requestId": request["id"], "exit": exit });
                    socket.send(tungstenite::Message::text(reply.to_string())).unwrap();
                }
                let _ = sent.send(request["payload"].take());
            }
        }
    });
    let client = t3_rpc::Client::connect(&url, |_| {}).unwrap();
    let env = Environment {
        label: "Local".into(),
        http_base: String::new(),
        access_token: String::new(),
        client,
    };
    app.environments.insert(thread.environment.clone(), env);
    commands
}

pub fn leave(app: &mut App, tx: &mut Tx, thread: &ThreadRef, show: &str) {
    let detail = app.get::<Store>().detail(thread).expect("the thread is open");
    let running = detail.items().rev().find(|item| {
        matches!(item.body, ItemBody::CommandExecution(_)) && item.status == Status::Running
    });
    let id = running.map(|item| item.id.clone());
    let bench = json!({
        "kind": "command", "taskId": id, "description": "bun run bench search --memory",
        "command": "bash -lc 'bun run bench search --memory'",
    });
    let agent = json!({
        "kind": "subagent", "taskId": "subagent", "description": "Benchmark the tokenizer",
        "childThreadId": "agent",
    });
    let watch = json!({
        "kind": "monitor", "taskId": "pull-request-watch:github.com/acme/atlas#218", "awaited": true,
        "description": "Watching pull request #218",
    });
    let deploy = json!({
        "kind": "command", "taskId": "deploy", "description": "Deploy to staging",
        "command": "bun run deploy --watch --region fra1 --region iad1 | tee deploy.log",
    });
    let unlock = json!({
        "kind": "command", "taskId": "unlock", "description": "Unlock the phone to install the app",
        "command": "xcrun devicectl device install app build/Atlas.app", "needsUserAction": true,
    });
    let request =
        |kind: &str| json!({ "id": "asks", "kind": kind, "createdAt": "2026-12-25T01:36:03.127Z" });
    let tasks = match show {
        "command" => json!([bench]),
        "works" => json!([watch, bench, agent, deploy]),
        "you" => json!([unlock, bench]),
        _ => json!([]),
    };
    fixtures::finish_turn(app, tx, thread);
    let mut patch = |thread: &str, patch: Value| fixtures::patch(app, tx, thread, patch);
    patch(
        "long",
        json!({
            "status": "completed", "activeRunId": null, "activityRunStatus": null,
            "pendingBackgroundTasks": tasks,
        }),
    );
    let now = t3_store::Timestamp::now();
    match show {
        "snoozed" => patch("long", json!({"snoozedAt": now, "snoozedUntil": now.plus(7_200_000)})),
        "settled" => {
            patch("long", json!({"settledOverride": "settled", "settledAt": now.plus(-180_000)}))
        }
        "woke" => patch(
            "long",
            json!({"snoozedAt": now.plus(-120_000), "snoozedUntil": now.plus(-60_000), "lastVisitedAt": null, "latestRunCompletedAt": null}),
        ),
        _ => {}
    }
    if matches!(show, "works" | "asked") {
        patch("agent", json!({ "pendingRuntimeRequest": request("command") }));
    }
    if show == "asked" {
        let side = json!({ "parentThreadId": "long", "sideChat": true, "rootThreadId": "long" });
        patch("issue", json!({ "lineage": side, "pendingRuntimeRequest": request("user_input") }));
    }
}
