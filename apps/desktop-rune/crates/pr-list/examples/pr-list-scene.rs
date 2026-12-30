//! The pull requests page against a stand-in server on this machine. `SCENE` picks what it answers:
//! `empty`, `signed-out`, `limited` (rate limited), `slow` (never), `merge` or `checkout` (both work),
//! `stack` (three layers), `checks` (a failed test) or `links` (a description linking to another pull
//! request).
//! `OPEN=1` opens the first one. Under `scripts/test-server.sh` it asks that server instead, after
//! adding the folder `REPO` as a project there.
//! `MACHINES=1` puts the same repository on two machines.

#[path = "../../images/examples/support/pictures.rs"]
mod pictures;

use std::net::{TcpListener, TcpStream};

use rune::{Cx, El, Tx, el};
use serde_json::{Value, json};
use t3_core::session::Session;
use t3_core::{App, Environment, EnvironmentId, Route, Slot, demo, intent};
use t3_store::NewProject;
use tungstenite::{Message, WebSocket};

fn main() {
    demo::run("Pull requests", (1200.0, 760.0), setup, view);
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    app.slot(&Slot::Page(t3_pr_list::PAGE), cx).unwrap_or_else(el)
}

fn setup(app: &mut App) {
    let folder = std::env::temp_dir().join(format!("pr-list-scene-{}", std::process::id()));
    t3_store::register(app);
    t3_prefs::register_in(app, &folder);
    t3_ui::register(app);
    t3_sidebar_chrome::register(app);
    // The scene has no sidebar, so its bars make room for the button that brings one back.
    if t3_sidebar_chrome::is_open(app) {
        t3_sidebar_chrome::toggle(app, &mut Tx::default());
    }
    t3_markdown::register(app);
    t3_pr_list::register(app);
    t3_pr_code::register(app);
    t3_pr_detail::register(app);
    if std::env::var("THEME").is_ok_and(|theme| theme == "light") {
        t3_settings_appearance::register(app);
        let light = t3_settings_appearance::library::Mode::Light;
        t3_settings_appearance::library::set_mode(app, &mut Tx::default(), light);
    }
    app.on_key = Some(t3_prefs::keys::on_key);
    app.on::<intent::Navigate>(|app, _, to| {
        eprintln!("goes to {:?}", to.0);
        app.route = to.0.clone();
    });
    if let (Ok(url), Ok(token)) = (std::env::var("T3_URL"), std::env::var("T3_TOKEN")) {
        return real(app, url, &token);
    }
    let environment = t3_store::fixtures::fill(app).long.environment;
    let client =
        t3_rpc::Client::connect(&serve("home"), |_| {}).expect("the stand-in server is up");
    if std::env::var_os("MACHINES").is_some() {
        app.on::<intent::AddContext>(|_, _, context| eprintln!("context {:?}", context.thread));
        app.on::<intent::InsertText>(|_, _, text| eprintln!("composer {:?}", text.thread));
        let mut project = serde_json::to_value(
            app.get::<t3_store::Store>().project(&environment, "atlas").unwrap().as_ref(),
        )
        .unwrap();
        project["id"] = json!("remote-atlas");
        project["workspaceRoot"] = json!("/work/remote-atlas");
        t3_store::fixtures::fill_machine(app, "remote", json!([project]));
        app.environments.insert(
            "remote".into(),
            Environment {
                label: "Studio".into(),
                http_base: String::new(),
                access_token: String::new(),
                client: t3_rpc::Client::connect(&serve("remote"), |_| {}).unwrap(),
            },
        );
    }
    let connected = Environment {
        label: "This computer".into(),
        http_base: String::new(),
        access_token: String::new(),
        client,
    };
    app.environments.insert(environment.clone(), connected);
    let handle = app.handle.clone().expect("the demo gives the app a handle");
    handle.update(move |app: &mut App, tx: &mut Tx| {
        app.emit(tx, intent::Connected(environment.clone()));
        if app.environments.contains_key("remote") {
            app.emit(tx, intent::Connected("remote".into()));
        }
        if std::env::var_os("OPEN").is_some() {
            t3_pr_list::open(app, tx, &environment, "https://github.com/acme/atlas/pull/412");
        } else {
            app.emit(tx, intent::Navigate(Route::Page(t3_pr_list::PAGE)));
        }
    });
}

fn real(app: &mut App, url: String, token: &str) {
    let session = Session::sign_in(&url, token).expect("signs in");
    let client = session.connect(|why| eprintln!("closed: {why}")).expect("connects");
    let access_token = session.access_token.clone();
    let server = Environment { label: "Test".into(), http_base: url, access_token, client };
    let environment = EnvironmentId::from("local");
    app.environments.insert(environment.clone(), server);
    let handle = app.handle.clone().expect("the demo gives the app a handle");
    handle.update(move |app: &mut App, tx: &mut Tx| {
        app.emit(tx, intent::Connected(environment.clone()));
        app.emit(tx, intent::Navigate(Route::Page(t3_pr_list::PAGE)));
        if let Ok(workspace_root) = std::env::var("REPO") {
            let project =
                NewProject { title: "Demo".into(), workspace_root, ..NewProject::default() };
            t3_store::create_project(app, tx, &environment, project, |_, _, made| {
                eprintln!("project: {:?}", made.map(|_| ()));
            });
        }
    });
}

fn serve(machine: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let url = format!("ws://{}/ws", listener.local_addr().expect("an address"));
    std::thread::spawn(move || {
        let stream = listener.accept().expect("the app connects").0;
        let mut socket = tungstenite::accept(stream).expect("a WebSocket");
        while let Ok(message) = socket.read() {
            if let Message::Text(frame) = message {
                let request: Value = serde_json::from_str(&frame).expect("JSON");
                if request["_tag"] == "Request" {
                    answer(&mut socket, &request, machine);
                }
            }
        }
    });
    url
}

fn answer(socket: &mut WebSocket<TcpStream>, request: &Value, machine: &str) {
    let (id, input) = (&request["id"], &request["payload"]);
    let tag = request["tag"].as_str().unwrap_or_default();
    if tag.starts_with("pullRequests") || tag.starts_with("git.") || tag.contains("ispatch") {
        eprintln!("{tag} {input} on {machine}");
    }
    let scene = std::env::var("SCENE").unwrap_or_default();
    let fail = |reason: &str, detail: &str| {
        let error = json!({ "_tag": "PullRequestError", "operation": "list", "reason": reason,
            "detail": detail, "message": detail });
        json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] })
    };
    let value = match (tag, scene.as_str()) {
        ("pullRequests.list", _) if machine == "remote" => Ok(list(input, true)),
        ("pullRequests.list", "slow") => return,
        ("pullRequests.list", "signed-out") => Err(fail(
            "cli-unauthenticated",
            "GitHub CLI is not authenticated. Run `gh auth login` and retry.",
        )),
        ("pullRequests.list", "limited") => {
            Err(fail("rate-limited", "GitHub API rate limit exceeded. It resets in 12 minutes."))
        }
        ("pullRequests.list", scene) => Ok(list(input, scene == "empty")),
        ("pullRequests.changeBreakdown", _) => {
            let number = input["number"].as_i64().unwrap_or_default();
            let (added, removed) =
                if number == 417 { (12480, 9310) } else { (number % 97 * 7 + 3, number % 31 * 3) };
            let lines = |additions: i64, deletions: i64| json!({"additions":additions,"deletions":deletions});
            Ok(
                json!({"code":lines(added-added/3-added/10,removed-removed/3), "tests":lines(added/3,removed/3), "mocks":lines(0,0), "generated":lines(0,0), "docs":lines(added/10,0)}),
            )
        }
        ("pullRequests.listStats", _) => Ok(json!({ "stats": [] })),
        ("pullRequests.filterOptions", _) => Ok(json!({
            "labels": [{ "name": "needs-triage", "color": "fbca04" }],
            "authors": [{ "login": "priya-n", "name": "Priya Nair", "avatarUrl": null }],
        })),
        ("pullRequests.invalidate", _) => Ok(Value::Null),
        ("pullRequests.runAction", _) => Ok(json!({ "state": "closed", "isDraft": false,
            "updatedAt": "2026-12-25T10:00:00Z", "observedAt": 1_798_192_800_000_i64 })),
        ("pullRequests.detail", "checks") => Ok(json!({"checks":[
            {"name":"Linux tests","status":"failure","url":"https://github.com/acme/atlas/actions/runs/42"},
            {"name":"Build desktop","status":"pending"},
            {"name":"Lint","status":"success","url":"https://github.com/acme/atlas/actions/runs/43"}
        ]})),
        ("pullRequests.detail", "merge") => Ok(json!({ "state": "open", "isDraft": false,
            "mergeability": "mergeable", "headSha": "4f1c2d3",
            "capabilities": { "actions": ["merge"], "mergeMethods": ["squash", "merge"],
                "stackActions": ["merge"] },
            "viewerPermissions": { "actions": ["merge"] },
            "mergeCapabilities": { "merge": false, "squash": true } })),
        ("pullRequests.stack", "merge") => Ok(Value::Null),
        ("pullRequests.detail", "links") => {
            let number = input["number"].as_i64().unwrap_or_default();
            let mut entry =
                entries().into_iter().find(|e| e["number"] == number).unwrap_or_default();
            entry["body"] = if number == 412 {
                json!(
                    "See [the avatar cache change](https://github.com/acme/atlas/pull/409) for the earlier fix."
                )
            } else {
                json!("Use cached avatars while the network is offline.")
            };
            Ok(entry)
        }
        ("pullRequests.activity", "links") => Ok(json!({})),
        ("pullRequests.detail", "stack") => {
            let number = input["number"].as_i64().unwrap_or_default();
            Ok(json!({ "state": "open", "isDraft": false, "mergeability": "mergeable",
                "number": number, "title": format!("Layer {number}"), "headSha": "4f1c2d3",
                "url": format!("https://github.com/acme/atlas/pull/{number}"),
                "author": { "login": "sam-lee", "avatarUrl": pictures::person("sam-lee") } }))
        }
        ("pullRequests.stack", "stack") => {
            let layer = |number: i64| {
                json!({ "number": number, "title": format!("Layer {number}"), "state": "open",
                    "headBranch": format!("branch-{number}"), "isDraft": false })
            };
            Ok(json!({ "number": 12, "url": "https://github.com/acme/atlas/stacks/12",
                "base": "main", "layers": [layer(405),layer(409), layer(412)] }))
        }
        ("pullRequests.detail", "checkout") => {
            let Some(mut detail) = entries().into_iter().find(|it| it["number"] == input["number"])
            else {
                return;
            };
            detail["workspaceRoot"] = json!("/home/dev/atlas");
            Ok(detail)
        }
        ("pullRequests.activity", "checkout") => Ok(json!({})),
        ("git.preparePullRequestThread", "checkout") => {
            let root = input["cwd"].as_str().unwrap_or_default();
            let path = (input["mode"] == "worktree").then(|| format!("{root}-412"));
            Ok(json!({ "branch": "branch-412", "worktreePath": path, "isOnPullRequestHead": true }))
        }
        ("orchestration.dispatchCommand", "checkout") => Ok(json!({ "sequence": 1 })),
        ("git.preparePullRequestThread", _) => Err(fail("failed", "The branch is gone.")),
        _ => return,
    };
    let exit = match value {
        Ok(value) => json!({ "_tag": "Success", "value": value }),
        Err(failure) => failure,
    };
    let reply = json!({ "_tag": "Exit", "requestId": id, "exit": exit });
    let _ = socket.send(Message::text(reply.to_string()));
}

fn ago(minutes: i64) -> String {
    let now = std::time::UNIX_EPOCH.elapsed().expect("a clock").as_secs() as i64;
    let at = now - minutes * 60;
    let (days, rest) = (at.div_euclid(86_400), at.rem_euclid(86_400));
    // Days since 1970 to a date, after Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute) = (rest / 3600, rest % 3600 / 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:00Z")
}

fn list(input: &Value, empty: bool) -> Value {
    let provider = |kind: &str, host: &str, configured: bool| {
        json!({ "host": host, "kind": kind, "searchesOnHost": true, "projectIds": ["atlas"],
            "actions": ["close", "merge", "ready", "reopen"], "configured": configured,
            "detail": if configured { Value::Null } else { json!("GitLab CLI is not signed in.") } })
    };
    let wanted = input["state"].as_str().unwrap_or("open").to_owned();
    let query = input["query"].as_str().unwrap_or_default().to_lowercase();
    let role = input["involvement"].as_str().unwrap_or("all").to_owned();
    let fits = |entry: &Value| {
        let text = entry["title"].as_str().unwrap_or_default().to_lowercase();
        (wanted == "all" || entry["state"] == wanted.as_str())
            && text.contains(&query)
            && match role.as_str() {
                "authored" => entry["author"]["login"] == "sam-lee",
                "reviewing" => entry["viewerReviewRequested"] == true,
                _ => true,
            }
    };
    let entries: Vec<Value> = if empty { Vec::new() } else { entries() };
    json!({
        "viewers": { "github.com": "sam-lee" },
        "providers": [provider("github", "github.com", true), provider("gitlab", "gitlab.com", false)],
        "entries": entries.into_iter().filter(fits).collect::<Vec<_>>(),
        "errors": [], "truncated": query.is_empty() && !empty, "nextCursors": {},
    })
}

fn entries() -> Vec<Value> {
    let bug = json!({ "name": "bug", "color": "d73a4a" });
    let web = json!({ "name": "area: web", "color": "0e8a16" });
    let perf = json!({ "name": "performance", "color": "5319e7" });
    let base = |number: i64, title: &str, author: &str, minutes: i64, more: Value| {
        let mut entry = json!({
            "provider": "github", "host": "github.com", "projectId": "atlas",
            "repository": "acme/atlas", "number": number, "title": title,
            "url": format!("https://github.com/acme/atlas/pull/{number}"),
            "author": { "login": author, "name": null, "avatarUrl": pictures::person(author) },
            "headBranch": format!("branch-{number}"), "baseBranch": "main", "state": "open",
            "isDraft": false, "mergeability": "mergeable", "additions": number % 97 * 7 + 3,
            "deletions": number % 31 * 3, "createdAt": ago(minutes + 900),
            "updatedAt": ago(minutes), "labels": [], "viewerReviewRequested": false,
        });
        entry.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        entry
    };
    let checking = std::env::var("SCENE").is_ok_and(|scene| scene == "checks");
    let mut entries = vec![
        base(
            412,
            "Keep the importer running when one file fails",
            "sam-lee",
            4,
            json!({ "reviewDecision": "approved", "checksState": if checking {"failing"} else {"passing"}, "labels": [bug, web] }),
        ),
        base(
            409,
            "Read avatars from disk before asking the network",
            "sam-lee",
            95,
            json!({ "mergeability": "conflicting", "labels": [perf], "stack": { "position": 2, "size": 3 } }),
        ),
        base(
            401,
            "Search threads by the files they changed, including files that were renamed or deleted since the thread ended",
            "sam-lee",
            1500,
            json!({ "isDraft": true, "checksState": "pending" }),
        ),
        base(
            415,
            "Show how long each command took",
            "noor-h",
            12,
            json!({ "viewerReviewRequested": true, "checksState": "passing", "visibility": "private" }),
        ),
        base(
            398,
            "Open links from the terminal in the built-in browser",
            "mateo",
            300,
            json!({ "viewerReviewRequested": true, "reviewDecision": "review-required", "labels": [web, bug, perf, { "name": "needs design", "color": "fbca04" }] }),
        ),
        base(
            417,
            "Bump the test runner",
            "renovate-bot",
            30,
            json!({ "checksState": "failing", "additions": 12480, "deletions": 9310 }),
        ),
        base(
            390,
            "Warn before a worktree with uncommitted work is removed",
            "ines-k",
            2900,
            json!({ "reviewDecision": "changes-requested", "labels": [bug] }),
        ),
        base(
            350,
            "Move the settings search to the server",
            "noor-h",
            9000,
            json!({ "state": "merged" }),
        ),
    ];
    let titles = [
        "Fix the caret after a paste",
        "Round the corners of image previews",
        "Say which server a thread is on",
        "Drop the old sync format",
        "Faster first paint",
    ];
    entries.extend((0..60).map(|at| {
        let title = titles[at as usize % titles.len()];
        let checks = if at % 3 == 0 { json!({ "checksState": "passing" }) } else { json!({}) };
        base(300 - at, title, ["mateo", "ines-k", "ada"][at as usize % 3], 3000 + at * 700, checks)
    }));
    entries
}
