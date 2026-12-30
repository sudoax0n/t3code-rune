//! Use this machine's MCP server from another app through its T3 Connect tunnel.

mod apps;

use std::time::Duration;

use rune::{El, Tx, col, el, row, text};
use serde_json::{Value, json};
use t3_core::{App, EnvironmentId, Slot};
use t3_prefs::{now_ms, parse_time, server, t};
use t3_ui::{Button, ButtonSize, Dialog, Icon, font};

use super::{connect, live};
use crate::{http, machine, note};
use apps::{Choice, Handoff};

const DIALOG: &str = "use-in-another-app";

#[derive(Default)]
struct Setup {
    machine: EnvironmentId,
    visit: u64,
    opened: u64,
    local: bool,
    checking: Option<String>,
    checked: Option<(String, bool)>,
    choice: Option<Choice>,
    access: Option<&'static str>,
    pending: bool,
    code: Option<(String, i64)>,
    error: Option<&'static str>,
}

impl Setup {
    fn invalidate(&mut self) {
        self.checked = None;
        self.checking = None;
        self.clear_code();
    }

    // Replies from a previous machine, tunnel or access choice must never reveal a code.
    fn clear_code(&mut self) {
        self.visit += 1;
        self.pending = false;
        self.code = None;
        self.error = None;
    }
}

pub fn register(app: &mut App) {
    app.insert(Setup::default());
    app.fill(Slot::Overlay(DIALOG), |app, _| {
        if t3_ui::is_open(app, DIALOG) && !t3_ui::is_open(app, "cloud-sign-in") {
            dialog(app);
        }
        el().absolute(0.0, 0.0).size(0.0, 0.0)
    });
    app.on::<t3_cloud::LinkLoaded>(|app, tx, loaded| {
        if t3_ui::is_open(app, DIALOG) && *app.get::<Setup>().machine == loaded.0 {
            probe(app, tx);
        }
    });
    app.on::<t3_cloud::LinksChanged>(|app, tx, _| {
        if t3_ui::is_open(app, DIALOG) && !app.get::<Setup>().local {
            probe(app, tx);
        }
    });
    app.on::<t3_core::intent::Disconnected>(|app, _, event| {
        let setup = app.get_mut::<Setup>();
        if setup.machine == event.0 {
            setup.access = None;
            setup.invalidate();
        }
    });
    app.on::<t3_cloud::AccountChanged>(|app, tx, _| {
        if t3_ui::is_open(app, DIALOG) {
            refresh(app, tx);
        }
    });
}

pub fn open(app: &mut App, tx: &mut Tx, machine: &EnvironmentId) {
    let visit = app.get::<Setup>().visit + 1;
    app.insert(Setup {
        machine: machine.clone(),
        local: server::is_local(machine),
        visit,
        opened: visit,
        ..Setup::default()
    });
    t3_ui::open(app, tx, DIALOG);
    refresh(app, tx);
    follow(app, visit);
}

// The host does not push tunnel changes. Stop showing the URL when it goes away.
fn follow(app: &App, opened: u64) {
    t3_ui::after(app, Duration::from_secs(5), move |app, _| {
        if !t3_ui::is_open(app, DIALOG) || app.get::<Setup>().opened != opened {
            return;
        }
        let machine = app.get::<Setup>().machine.clone();
        if t3_cloud::account(app).is_some() {
            t3_cloud::load_link(app, &machine);
        }
        follow(app, opened);
    });
}

fn refresh(app: &mut App, tx: &mut Tx) {
    let setup = app.get_mut::<Setup>();
    setup.invalidate();
    let id = setup.machine.clone();
    if t3_cloud::account(app).is_some() {
        t3_cloud::refresh(app, tx);
        t3_cloud::load_link(app, &id);
    }
    tx.animated();
}

fn address(app: &App, id: &str) -> Option<String> {
    if !t3_cloud::has_active_tunnel(app, id) || t3_cloud::link_state_error(app, id).is_some() {
        return None;
    }
    let link = t3_cloud::link_state(app, id)?;
    if app.get::<Setup>().local {
        return apps::tunnel_url(link.tunnel_hostname.as_deref()?);
    }
    let found = t3_cloud::linked_environments(app).iter().find(|it| it.environment_id == id)?;
    if found.endpoint.provider_kind != t3_cloud::ProviderKind::CloudflareTunnel {
        return None;
    }
    let base = found.endpoint.http_base_url.trim_end_matches('/');
    apps::tunnel_url(base.strip_prefix("https://")?)
}

fn probe(app: &mut App, _: &mut Tx) {
    let setup = app.get::<Setup>();
    if t3_cloud::account(app).is_none()
        || !server::capability(app, &setup.machine, "mcpApprovalCodes")
    {
        return;
    }
    let Some(url) = address(app, &setup.machine) else {
        app.get_mut::<Setup>().invalidate();
        return;
    };
    if setup.checking.as_ref() == Some(&url)
        || setup.checked.as_ref().is_some_and(|(old, _)| *old == url)
    {
        return;
    }
    let setup = app.get_mut::<Setup>();
    setup.clear_code();
    setup.checked = None;
    setup.checking = Some(url.clone());
    let (visit, machine) = (setup.visit, setup.machine.clone());
    http::post(app, &machine, "/api/connect/reachability", json!({}), move |app, tx, reply| {
        let setup = app.get_mut::<Setup>();
        if setup.visit == visit && setup.checking.as_ref() == Some(&url) {
            setup.checking = None;
            let reached = reply.is_ok_and(|value| value["status"] == "reachable");
            setup.checked = Some((url, reached));
            tx.animated();
        }
    });
}

fn reset(app: &mut App, _: &mut Tx) {
    let setup = app.get_mut::<Setup>();
    *setup = Setup { visit: setup.visit + 1, ..Setup::default() };
}

fn manage(app: &mut App, tx: &mut Tx) {
    let id = app.get::<Setup>().machine.clone();
    t3_ui::close(app, tx, DIALOG);
    reset(app, tx);
    super::show(app, tx, &id);
}

fn dialog(app: &App) {
    let setup = app.get::<Setup>();
    let id = &setup.machine;
    let title = t(app, "Use in another app", &[]);
    Dialog::new(DIALOG, title).width(480.0).scroll_body(440.0).on_close(reset).build(
        app,
        |dialog| {
            let dialog = dialog.footer_lead(
                Button::new(t(app, "Manage access", &[]))
                    .ghost()
                    .key("manage-mcp")
                    .size(ButtonSize::Sm)
                    .on_press(manage)
                    .build(app),
            );
            let retry = || Button::new(t(app, "Try again", &[])).key("retry-mcp").on_press(refresh);
            let Some(env) = live::environment(app, id) else {
                return dialog.description(t(app, "Connect this environment first.", &[]));
            };
            if !env.online {
                return dialog.description(t(
                    app,
                    "Connect to {environment} first.",
                    &[("environment", env.label.into())],
                ));
            }
            if !t3_cloud::is_configured(app) {
                return dialog.description(t(
                    app,
                    "T3 Connect is not available in this build.",
                    &[],
                ));
            }
            if connect::is_signed_out(app) {
                return dialog
                    .description(t(app, "Sign in to T3 Connect", &[]))
                    .child(connect::sign_in(app));
            }
            let dialog = dialog.description(env.label);
            let checking = t(app, "Checking T3 Connect…", &[]);
            if env.scopes.is_none()
                && let Some(failure) = env.failure
            {
                let machine = id.clone();
                return dialog.description(failure).action(
                    Button::new(t(app, "Try again", &[])).key("retry-session").on_press(
                        move |app, tx| {
                            live::follow(app, &machine);
                            refresh(app, tx);
                        },
                    ),
                );
            }
            if t3_cloud::account(app).is_none()
                || !server::is_loaded(app, id)
                || env.scopes.is_none()
            {
                return dialog.description(checking);
            }
            let hosted = server::capability(app, id, "mcpHostedApproval");
            if !server::capability(app, id, "mcpApprovalCodes") {
                return dialog.description(t(
                    app,
                    "Update the server to use T3 Code Rune in another app.",
                    &[],
                ));
            }
            if !connect::is_offered(app, &env) {
                return dialog.description(t(
                    app,
                    "Your session does not have permission to check T3 Connect.",
                    &[],
                ));
            }
            if let Some(why) = machine::policy_denies(app, id, "remoteClients") {
                return dialog.description(why);
            }
            if let Some(error) = t3_cloud::link_state_error(app, id) {
                return dialog.description(error).action(retry());
            }
            let Some(link) = t3_cloud::link_state(app, id) else {
                return dialog.description(checking).action(retry());
            };
            if !t3_cloud::has_active_tunnel(app, id) {
                let tunnel = connect::Switch::Tunnel;
                if let Some(why) = connect::blocked(app, &env, tunnel, true) {
                    return dialog.description(why);
                }
                if link.linkable_here == Some(false) {
                    return dialog.description(t(app, "Turn on T3 Connect on the host.", &[]));
                }
                let machine = id.clone();
                let title = t(
                    app,
                    "Turn on T3 Connect for {environment}",
                    &[("environment", env.label.into())],
                );
                let dialog = if let Some(error) = t3_cloud::link_error(app, id) {
                    dialog.child(note(app, error))
                } else {
                    dialog
                };
                let why = "T3 Connect gives this machine a public address. Each app still needs your approval.";
                return dialog.description(title).child(note(app, t(app, why, &[]))).action(
                    Button::new(t(app, "Turn on", &[]))
                        .key("mcp-enable")
                        .primary()
                        .busy(t3_cloud::is_link_busy(app, id))
                        .on_press(move |app, tx| {
                            connect::change(app, tx, tunnel, true, std::slice::from_ref(&machine))
                        }),
                );
            }
            let Some(url) = address(app, id) else {
                return dialog
                    .description(t(app, "Could not reach T3 Connect.", &[]))
                    .action(retry());
            };
            match &setup.checked {
                Some((checked, true)) if *checked == url => steps(app, dialog, setup, &url, hosted),
                Some(_) => dialog.description(t(app, "T3 Connect is offline", &[])).action(retry()),
                None => dialog.description(checking).action(retry()),
            }
        },
    );
}

const LEVELS: [(&str, &str, &str); 5] = [
    ("read-only", "Read only", "READ"),
    ("approval-required", "Approval required", "SUPERVISED"),
    ("auto-accept-edits", "Auto-accept edits", "EDITS"),
    ("auto", "Auto", "AUTO"),
    ("full-access", "Full access", "FULL"),
];

fn allowed(app: &App, id: &str, access: &str) -> bool {
    let has = |scope| live::permission(app, id, scope) == Some(true);
    let ceiling = server::config(app, id)
        .and_then(|config| config.get("managedPolicy"))
        .and_then(|policy| policy["limits"]["maxRuntimeMode"].as_str());
    let rank = |access: &str| LEVELS.iter().position(|(level, _, _)| *level == access);
    let permitted = access == "read-only" || ceiling.is_none_or(|mode| rank(access) <= rank(mode));
    permitted
        && has("access:write")
        && has("orchestration:read")
        && (access == "read-only" || has("orchestration:operate"))
        && (access != "full-access" || has("settings:write") && has("source-control:write"))
}

fn back(app: &mut App, tx: &mut Tx) {
    let setup = app.get_mut::<Setup>();
    if setup.access.take().is_none() {
        setup.choice = None;
    }
    setup.clear_code();
    tx.animated();
}

fn steps(app: &App, dialog: Dialog, setup: &Setup, url: &str, hosted: bool) -> Dialog {
    let Some(choice) = setup.choice else {
        let choices = apps::APPS.into_iter().map(|choice| {
            let title = if choice == Choice::Other {
                t(app, choice.name(), &[])
            } else {
                choice.name().to_owned()
            };
            Button::new(title)
                .key(format!("app-{choice:?}"))
                .fill_width()
                .on_press(move |app, tx| {
                    app.get_mut::<Setup>().choice = Some(choice);
                    tx.animated();
                })
                .build(app)
        });
        return dialog.child(col().w_full().gap(5.0).children(choices));
    };
    let dialog = dialog.action(Button::new(t(app, "Back", &[])).key("mcp-back").on_press(back));
    let name = choice.name();
    if !hosted && setup.access.is_none_or(|level| !allowed(app, &setup.machine, level)) {
        let title = if choice == Choice::Other {
            t(app, "What can the app do?", &[])
        } else {
            t(app, "What can {app} do?", &[("app", name.into())])
        };
        let levels = LEVELS.into_iter().map(|(level, label, _)| {
            Button::new(t(app, label, &[]))
                .key(level)
                .fill_width()
                .disabled(!allowed(app, &setup.machine, level))
                .on_press(move |app, tx| {
                    let setup = app.get_mut::<Setup>();
                    setup.clear_code();
                    setup.access = Some(level);
                    tx.animated();
                })
                .build(app)
        });
        let why = if allowed(app, &setup.machine, "read-only") {
            "Full access runs commands and edits files without asking."
        } else {
            "This device needs the Manage access permission."
        };
        return dialog
            .description(title)
            .child(col().w_full().gap(6.0).children(levels))
            .child(note(app, t(app, why, &[])));
    }
    let mut body = col()
        .w_full()
        .gap(10.0)
        .child(note(app, t(app, choice.instruction(), &[])))
        .child(handoff(app, choice, url))
        .child(copy_row(app, "URL", url));
    if hosted {
        let words = "When the app opens the sign-in page, choose what it may do and approve with your T3 Connect account.";
        body = body.child(note(app, t(app, words, &[])));
    } else if let Some(access) = setup.access {
        body = body.child(approval(app, setup, access));
    }
    dialog.child(body).action(Button::new(t(app, "Done", &[])).primary().key("mcp-done").on_press(
        |app, tx| {
            t3_ui::close(app, tx, DIALOG);
            reset(app, tx);
        },
    ))
}

fn handoff(app: &App, choice: Choice, url: &str) -> El {
    let (label, link, copy) = match choice.handoff(url) {
        Handoff::Open(link) => ("Open in {app}", link, None),
        Handoff::CopyUrl(link) => {
            ("Copy URL and open {app}", link.to_owned(), Some(url.to_owned()))
        }
        Handoff::Message(link, message) => {
            ("Copy message and open {app}", link.to_owned(), Some(message))
        }
        Handoff::Commands(commands) => return copy_row(app, "Commands", &commands),
        Handoff::Manual => return el().size(0.0, 0.0),
    };
    Button::new(t(app, label, &[("app", choice.name().into())]))
        .key("mcp-open")
        .lead(Icon::ExternalLink)
        .on_press(move |app, tx| {
            if let Some(value) = &copy {
                t3_ui::copy(tx, value.clone());
            }
            t3_ui::open_link(app, tx, &link);
        })
        .build(app)
}

fn copy_row(app: &App, label: &str, value: &str) -> El {
    let key = format!("copy-mcp-{label}");
    let value = value.to_owned();
    let words =
        text(value.clone()).font(font::SMALL).color(app.colors.text).wrap().min_w(0.0).grow(1.0);
    let copy =
        t3_ui::copy_button(app, &key, &t(app, "Copy", &[]), ButtonSize::Sm, move |_| value.clone());
    row().w_full().gap(6.0).items_center().child(words).child(copy)
}

fn approval(app: &App, setup: &Setup, access: &str) -> El {
    let label =
        LEVELS.into_iter().find(|(id, _, _)| *id == access).map_or(access, |(_, name, _)| name);
    let title = t(app, "Code to approve {access}", &[("access", t(app, label, &[]).into())]);
    let mut area =
        col().w_full().gap(5.0).child(text(title).font(font::SMALL_MEDIUM).color(app.colors.text));
    if let Some((code, expires)) = &setup.code
        && *expires > now_ms()
    {
        let words = t(
            app,
            "Expires at {time} · one use",
            &[("time", t3_prefs::tr(app).time(*expires).into())],
        );
        return area.child(copy_row(app, "Code", code)).child(note(app, words));
    }
    if let Some(error) = setup.error {
        area = area.child(note(app, t(app, error, &[])));
    } else if setup.code.is_some() {
        area = area.child(note(app, t(app, "The code expired.", &[])));
    }
    let label = if setup.code.is_some() { "New code" } else { "Get code" };
    area.child(
        Button::new(t(app, label, &[]))
            .key("mcp-code")
            .busy(setup.pending)
            .disabled(!allowed(app, &setup.machine, access))
            .on_press(mint)
            .build(app),
    )
}

fn read_code(reply: &Value, access: &str) -> Option<(String, i64)> {
    if reply["access"] != access || !reply["purpose"].is_null() {
        return None;
    }
    let value = reply["credential"].as_str()?.trim();
    // The sign-in page reads the grant from the code itself (contracts/auth.ts).
    let (_, _, prefix) = LEVELS.iter().find(|(level, _, _)| *level == access)?;
    let (grant, token) = value.split_once('-')?;
    if !grant.eq_ignore_ascii_case(prefix)
        || token.len() != 12
        || !token
            .bytes()
            .all(|b| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(&b.to_ascii_uppercase()))
    {
        return None;
    }
    let expires = parse_time(reply["expiresAt"].as_str()?)?;
    (expires > now_ms()).then(|| (value.to_owned(), expires))
}

fn mint(app: &mut App, tx: &mut Tx) {
    let setup = app.get::<Setup>();
    let Some(access) = setup.access else { return };
    if setup.pending
        || setup.code.as_ref().is_some_and(|(_, expires)| *expires > now_ms())
        || !allowed(app, &setup.machine, access)
        || !server::capability(app, &setup.machine, "mcpApprovalCodes")
    {
        return;
    }
    if server::capability(app, &setup.machine, "mcpHostedApproval")
        || machine::policy_denies(app, &setup.machine, "remoteClients").is_some()
        || !setup
            .checked
            .as_ref()
            .is_some_and(|(url, ok)| *ok && address(app, &setup.machine).as_ref() == Some(url))
    {
        return;
    }
    let (machine, visit) = (setup.machine.clone(), setup.visit);
    let setup = app.get_mut::<Setup>();
    setup.pending = true;
    setup.error = None;
    tx.animated();
    let body = json!({"label":"App sign-in","access":access});
    http::post(app, &machine, "/api/auth/pairing-token", body, move |app, tx, reply| {
        let setup = app.get_mut::<Setup>();
        if setup.visit != visit {
            return;
        }
        setup.pending = false;
        let failure = if reply.is_ok() {
            "The server returned an invalid or expired code. Try again."
        } else {
            "Could not get a code. Try again."
        };
        setup.code = reply.ok().and_then(|value| read_code(&value, access));
        setup.error = setup.code.is_none().then_some(failure);
        if let Some((_, expires)) = &setup.code {
            let delay = Duration::from_millis((expires - now_ms()).max(0) as u64);
            t3_ui::after(app, delay, |_, tx| tx.animated());
        }
        tx.animated();
    });
}

#[test]
fn rejects_ordinary_pairing_codes_and_another_access_level() {
    let mut reply = json!({"credential":"example", "expiresAt":"2099-01-01T00:00:00Z"});
    assert!(read_code(&reply, "auto").is_none());
    reply["access"] = json!("full-access");
    assert!(read_code(&reply, "auto").is_none());
    reply["access"] = json!("auto");
    assert!(read_code(&reply, "auto").is_none());
    reply["credential"] = json!("FULL-222222222222");
    assert!(read_code(&reply, "auto").is_none());
    reply["credential"] = json!("AUTO-222222222222");
    assert!(read_code(&reply, "auto").is_some());
    reply["purpose"] = json!("peer-link");
    assert!(read_code(&reply, "auto").is_none());
    reply["purpose"] = Value::Null;
    reply["expiresAt"] = json!("2025-01-01T00:00:00Z");
    assert!(read_code(&reply, "auto").is_none());
}

#[test]
fn disconnect_discards_only_the_selected_machines_code_and_pending_replies() {
    use t3_core::intent::Disconnected;

    let mut app = App::default();
    let mut tx = Tx::default();
    register(&mut app);
    let setup = app.get_mut::<Setup>();
    setup.machine = "studio".into();
    setup.checked = Some(("https://example.org/mcp".to_owned(), true));
    setup.code = Some(("example".to_owned(), now_ms() + 60_000));
    setup.access = Some("full-access");
    let visit = setup.visit;
    app.emit(&mut tx, Disconnected("other".into()));
    assert!(app.get::<Setup>().code.is_some());
    app.emit(&mut tx, Disconnected("studio".into()));
    let setup = app.get::<Setup>();
    assert!(setup.code.is_none());
    assert!(setup.access.is_none());
    assert!(setup.checked.is_none());
    assert_ne!(setup.visit, visit);
}
