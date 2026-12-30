//! Read a conversation through its parent's link without opening a composer or a client session.

use std::time::Duration;

use rune::{El, Tx, col, el, text};
use serde_json::json;
use t3_core::{App, Route, Slot, intent};
use t3_prefs::{server::LinkedThreadRequest, t};
use t3_store::{DetailState, Item, ItemBody, linked_thread};
use t3_ui::{Button, Dialog, font};

const DIALOG: &str = "linked-thread";

#[derive(Default)]
struct Pairing {
    window: Option<t3_core::WindowKey>,
    via_label: String,
    pending: Option<t3_store::Id>,
    error: Option<String>,
}

pub fn register(app: &mut App) {
    app.insert(Pairing::default());
    app.on::<LinkedThreadRequest>(|app, tx, request| {
        let previous = app.get::<Pairing>().window.clone();
        app.within(previous.as_ref(), |app| t3_ui::close(app, tx, DIALOG));
        *app.get_mut::<Pairing>() = Pairing {
            window: app.window().cloned(),
            via_label: crate::machine::label(app, &request.via).to_owned(),
            ..Pairing::default()
        };
        t3_store::open_linked(app, request.via.clone(), request.target.clone());
        t3_ui::open(app, tx, DIALOG);
    });
    app.on::<t3_store::EnvironmentForgotten>(|app, tx, event| {
        if linked_thread(app)
            .is_some_and(|view| view.via == event.0 || view.target.environment == event.0)
        {
            let owner = app.get::<Pairing>().window.clone();
            app.within(owner.as_ref(), |app| t3_ui::close(app, tx, DIALOG));
            t3_store::close_linked(app);
        }
    });
    app.on::<intent::Disconnected>(|app, tx, event| {
        if linked_thread(app).is_some_and(|view| view.via == event.0)
            && app.get::<Pairing>().pending.is_some()
        {
            unavailable(app, tx);
        }
    });
    app.on::<intent::Connected>(|app, tx, event| {
        let owner = app.get::<Pairing>().window.clone();
        app.within(owner.as_ref(), |app| {
            let Some(view) = linked_thread(app) else { return };
            if !t3_ui::is_open(app, DIALOG) {
                return t3_store::close_linked(app);
            }
            let target = view.target.clone();
            if event.0 == target.environment {
                t3_ui::close(app, tx, DIALOG);
                t3_store::close_linked(app);
                app.emit(tx, intent::Navigate(Route::Thread(target)));
            } else if event.0 == view.via {
                t3_store::open_linked(app, event.0.clone(), target);
            }
        });
    });
    app.fill(Slot::Overlay(DIALOG), |app, _| {
        if let Some(view) = linked_thread(app) {
            let name = &view.detail.thread.title;
            let title = if name.is_empty() { t(app, "Linked thread", &[]) } else { name.clone() };
            Dialog::new(DIALOG, title)
                .width(780.0)
                .scroll_body(600.0)
                .on_close(|app, _| t3_store::close_linked(app))
                .build(app, |dialog| {
                    let pair = app.get::<Pairing>();
                    let label = if pair.pending.is_some() {
                        "Connecting…"
                    } else {
                        "Connect to interact"
                    };
                    let connect = Button::new(t(app, label, &[]))
                        .key("linked-connect")
                        .disabled(pair.pending.is_some() || view.detail.state != DetailState::Live)
                        .primary()
                        .on_press(connect);
                    let via = crate::machine::label(app, &view.via);
                    let via = if via.is_empty() { pair.via_label.as_str() } else { via };
                    dialog
                        .description(t(app, "Read only through {via}", &[("via", via.into())]))
                        .child(conversation(app, view))
                        .action(connect)
                });
        }
        el()
    });
}

fn conversation(app: &App, view: &t3_store::LinkedThread) -> El {
    let detail = &view.detail;
    let mut body = col().w_full().gap(14.0);
    if detail.state == DetailState::Live && detail.has_older() {
        let older = Button::new(t(app, "Load earlier messages", &[]))
            .key("linked-older")
            .disabled(detail.is_loading_older())
            .on_press(t3_store::older_linked)
            .build(app);
        body =
            body.child(older).children(detail.older_error().map(|error| crate::note(app, error)));
    }
    if detail.state == DetailState::Live && detail.items().next().is_none() {
        body = body.child(crate::note(app, t(app, "No messages yet", &[])));
    }
    body = body.children(detail.items().filter_map(|item| line(app, item)));
    match &detail.state {
        DetailState::Stale | DetailState::Failed(_) => {
            let reason = if let DetailState::Failed(error) = &detail.state {
                error.clone()
            } else {
                t(app, "The connection was lost.", &[])
            };
            let retry = Button::new(t(app, "Retry", &[]))
                .key("linked-retry")
                .on_press(|app, tx| {
                    if let Some(view) = linked_thread(app) {
                        t3_store::open_linked(app, view.via.clone(), view.target.clone());
                        tx.animated();
                    }
                })
                .build(app);
            body = body.child(crate::note(app, reason)).child(retry);
        }
        DetailState::Loading if !detail.is_loaded() => {
            body = body.child(crate::note(app, t(app, "Loading…", &[])))
        }
        _ => {}
    }
    body.children(
        app.get::<Pairing>()
            .error
            .as_ref()
            .map(|error| crate::note(app, error.clone()).role("alert")),
    )
}

fn line(app: &App, item: &Item) -> Option<El> {
    let joined;
    let (who, words) = match &item.body {
        ItemBody::UserMessage(body) => ("User", body.text.as_str()),
        ItemBody::TodoList(body) => {
            joined =
                body.steps.iter().map(|step| step.text.as_str()).collect::<Vec<_>>().join("\n");
            ("Tasks", joined.as_str())
        }
        ItemBody::UserInputRequest(body) => {
            joined =
                body.questions.iter().map(|q| q.question.as_str()).collect::<Vec<_>>().join("\n");
            ("Questions", joined.as_str())
        }
        ItemBody::FileChange(body) => ("File change", body.file_name.as_str()),
        ItemBody::AssistantMessage(body) => ("Assistant", body.text.as_str()),
        ItemBody::ProposedPlan(body) => ("Plan", body.markdown.as_str()),
        ItemBody::Reasoning(body) => ("Reasoning", body.text.as_str()),
        ItemBody::CommandExecution(body) => ("Command", body.input.as_str()),
        ItemBody::DynamicTool(body) => ("Tool", body.tool_name.as_deref()?),
        ItemBody::Subagent(body) => (
            "Subagent",
            body.result.as_deref().or(body.progress.as_deref()).unwrap_or(&body.prompt),
        ),
        ItemBody::Notification(body) => ("Notification", body.summary.as_str()),
        ItemBody::Error(body) => ("Error", body.failure.message.as_str()),
        _ => return None,
    };
    if words.is_empty() {
        return None;
    }
    let title = text(t(app, who, &[])).font(font::SMALL_MEDIUM).color(app.colors.text_muted);
    let content = text(words.to_owned())
        .font(font::BODY)
        .color(app.colors.text)
        .wrap_anywhere()
        .selectable(true);
    Some(
        col().key(format!("linked-item-{}", item.id)).w_full().gap(4.0).child(title).child(content),
    )
}

fn connect(app: &mut App, tx: &mut Tx) {
    if app.get::<Pairing>().pending.is_some() {
        return;
    }
    let Some(view) = linked_thread(app) else { return };
    if view.detail.state != DetailState::Live
        || !t3_prefs::server::capability(app, &view.via, "linkClientPairing")
        || !crate::machine::may(app, &view.via, "access:write")
    {
        return unavailable(app, tx);
    }
    let (via, target) = (view.via.clone(), view.target.clone());
    let request = t3_store::new_id();
    let pairing = app.get_mut::<Pairing>();
    pairing.pending = Some(request.clone());
    pairing.error = None;
    tx.animated();
    let timeout = request.clone();
    t3_ui::after(app, Duration::from_secs(45), move |app, tx| {
        if pending(app, &timeout) {
            unavailable(app, tx);
        }
    });
    app.call(
        &via,
        "peerLinks.pairClient",
        json!({"environmentId":target.environment}),
        move |app, tx, result| {
            if !pending(app, &request) {
                return;
            }
            let Ok(reply) = result else { return unavailable(app, tx) };
            if reply["type"] != "credential" || reply["environmentId"] != *target.environment {
                return unavailable(app, tx);
            }
            let Some(code) = reply["credential"].as_str() else { return unavailable(app, tx) };
            let addresses = reply["urls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|url| t3_backend::PairingTarget::from_host(url.as_str()?, code).ok())
                .collect::<Vec<_>>();
            pair(app, tx, request, addresses.into_iter());
        },
    );
}

fn pending(app: &App, request: &t3_store::Id) -> bool {
    t3_ui::is_open(app, DIALOG)
        && linked_thread(app).is_some()
        && app.get::<Pairing>().pending.as_ref() == Some(request)
}

// Only try the next address while the same pairing request is still open. The backend
// checks that the address answers as the requested machine before redeeming its code.
fn pair(
    app: &mut App,
    tx: &mut Tx,
    request: t3_store::Id,
    mut addresses: std::vec::IntoIter<t3_backend::PairingTarget>,
) {
    let Some(view) = linked_thread(app) else { return };
    let Some(address) = addresses.next() else { return unavailable(app, tx) };
    let owner = app.window().cloned();
    t3_backend::pair_route(app, &view.target.environment, address, move |app, tx, result| {
        if result.is_err() {
            app.within(owner.as_ref(), |app| {
                if pending(app, &request) {
                    pair(app, tx, request, addresses);
                }
            });
        }
    });
}

fn unavailable(app: &mut App, tx: &mut Tx) {
    let error =
        t(app, "Could not connect. Add this machine with a pairing code in Environments.", &[]);
    let pairing = app.get_mut::<Pairing>();
    pairing.pending = None;
    pairing.error = Some(error);
    tx.animated();
}
