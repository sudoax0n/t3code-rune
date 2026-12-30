//! "Link": lets one environment's agents work on another machine.

use rune::{El, TextEdit, Tx, col};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use t3_core::{App, EnvironmentId};
use t3_prefs::{server, t, t_in};
use t3_ui::{Button, Dialog, Select, SelectOption, Toast, Toggle};

use super::{Connections, field, linked, state};
use crate::access::create::mint_link_code;
use crate::{machine, share};

const DIALOG: &str = "link-environment";
const ANOTHER: &str = "";

#[derive(Default)]
pub struct Form {
    host: Option<EnvironmentId>,
    /// A connected environment, or `None` for an address typed by hand.
    machine: Option<EnvironmentId>,
    address: TextEdit,
    code: TextEdit,
    access: Option<&'static str>,
    /// The picked machine would not give a code, so one has to be pasted.
    ask_code: bool,
    busy: bool,
    several: bool,
    selected: HashSet<EnvironmentId>,
    reverse: bool,
    errors: Vec<String>,
    // Keep the name after a failed relay request, while asking for a code.
    picked_label: Option<String>,
}

struct Access {
    id: &'static str,
    label: &'static str,
    context: Option<&'static str>,
    detail: &'static str,
}

static ACCESS: [Access; 5] = [
    Access {
        id: "read-only",
        label: "Read only",
        context: None,
        detail: "Read projects and threads. Cannot start, message or change anything.",
    },
    Access {
        id: SUPERVISED,
        label: "Supervised",
        context: Some("permission mode, agent asks before acting"),
        detail: "Ask before commands and file changes.",
    },
    Access {
        id: "auto-accept-edits",
        label: "Auto-accept edits",
        context: None,
        detail: "Auto-approve edits, ask before other actions.",
    },
    Access {
        id: "auto",
        label: "Auto",
        context: Some("permission mode, provider approves routine actions"),
        detail: "Supported providers approve routine actions; others still ask.",
    },
    Access {
        id: "full-access",
        label: "Full access",
        context: None,
        detail: "Allow commands and edits without prompts.",
    },
];
const SUPERVISED: &str = "approval-required";

pub fn access_label(app: &App, id: &str) -> String {
    match ACCESS.iter().find(|access| access.id == id) {
        Some(Access { label, context: Some(context), .. }) => t_in(app, context, label, &[]),
        Some(access) => t(app, access.label, &[]),
        None => id.to_owned(),
    }
}

fn form(app: &mut App) -> &mut Form {
    &mut state(app).link
}

fn address_field(app: &mut App) -> &mut TextEdit {
    let form = form(app);
    form.code = TextEdit::default();
    &mut form.address
}

fn code_field(app: &mut App) -> &mut TextEdit {
    &mut form(app).code
}

/// Other connected machines the host can be linked with.
fn machines(app: &App, host: &str) -> Vec<EnvironmentId> {
    let mut ids = machine::ordered(app);
    ids.retain(|id| **id != *host && server::capability(app, id, "peerLinks"));
    ids
}

pub fn open(app: &mut App, tx: &mut Tx, host: &EnvironmentId) {
    for source in linked::hosts(app) {
        linked::refresh(app, &source.id);
    }
    let machine = machines(app, host).into_iter().next();
    *form(app) = Form { host: Some(host.clone()), machine, ..Form::default() };
    t3_ui::open(app, tx, DIALOG);
}

/// An address that another machine can reach, preferring the route already in use.
fn address(app: &App, id: &str) -> Option<String> {
    let base = &app.environments.get(id)?.http_base;
    if !share::is_loopback(base) {
        return Some(base.trim_end_matches('/').to_owned());
    }
    share::ways(app, id, "").into_iter().next().map(|way| way.origin)
}

fn can_mint(app: &App, id: &str) -> bool {
    machine::may(app, id, "access:write")
        && server::capability(app, id, "peerLinkPairingCodes")
        && machine::policy_denies(app, id, "linkedEnvironments").is_none()
}

fn through(app: &App, form: &Form) -> Option<linked::Route> {
    let id = form.machine.as_ref()?;
    if form.ask_code || can_mint(app, id) || !form.code.text.trim().is_empty() {
        return None;
    }
    linked::routes(app, form.host.as_ref()?).into_iter().find(|route| &route.target == id)
}

fn batch_choices(app: &App, host: &str) -> Vec<EnvironmentId> {
    machines(app, host)
        .into_iter()
        .filter(|id| {
            can_mint(app, id) && address(app, id).is_some() && linked::unlinked(app, host, id)
        })
        .collect()
}

fn target_label<'a>(app: &'a App, form: &'a Form, id: &'a str) -> &'a str {
    if app.environments.contains_key(id) {
        machine::label(app, id)
    } else {
        form.picked_label.as_deref().unwrap_or(id)
    }
}

fn can_reverse(app: &App, form: &Form) -> bool {
    let Some(host) = &form.host else { return false };
    if !can_mint(app, host) || address(app, host).is_none() {
        return false;
    }
    let eligible = |id: &EnvironmentId| can_mint(app, id) && linked::unlinked(app, id, host);
    if form.several {
        !form.selected.is_empty() && form.selected.iter().all(eligible)
    } else {
        form.machine.as_ref().is_some_and(eligible)
    }
}

fn is_ready(app: &App, form: &Form) -> bool {
    let Some(host) = &form.host else { return false };
    if !machine::may(app, host, "access:write") {
        return false;
    }
    if form.several {
        let choices = batch_choices(app, host);
        return !form.selected.is_empty() && form.selected.iter().all(|id| choices.contains(id));
    }
    if through(app, form).is_some() {
        return true;
    }
    let known = form.machine.as_ref().and_then(|id| address(app, id));
    (known.is_some() || !form.address.text.trim().is_empty())
        && ((!form.ask_code && form.machine.as_ref().is_some_and(|id| can_mint(app, id)))
            || !form.code.text.trim().is_empty())
}

pub fn dialog(app: &App) {
    let form = &app.get::<Connections>().link;
    let host = form.host.as_deref().unwrap_or_default();
    let source = machine::label(app, host);
    let title = if form.several {
        t(app, "Link several machines from {source}", &[("source", source.into())])
    } else {
        match &form.machine {
            Some(id) => {
                let target = target_label(app, form, id);
                let args = [("source", source.into()), ("target", target.into())];
                t(app, "Link {source} to {target}", &args)
            }
            None => t(app, "Link {label} to another machine", &[("label", source.into())]),
        }
    };
    Dialog::new(DIALOG, title).width(448.0).locked(form.busy).build(app, |dialog| {
        let words = if form.several {
            "Agents here can then launch, message and wait on threads on each machine you pick. Each appears under Clients in that machine's Sharing & access, where it can be revoked."
        } else {
            "Agents here can then launch, message and wait on threads there. It appears under Authorized clients in that environment's Sharing & access, where it can be revoked."
        };
        let label = if form.busy {
            t(app, "Linking…", &[])
        } else {
            t_in(app, "verb, links an environment", "Link", &[])
        };
        let submit = Button::new(label)
            .key("link-submit")
            .primary()
            .busy(form.busy)
            .disabled(!is_ready(app, form))
            .on_press(submit);
        dialog
            .description(t(app, words, &[]))
            .child(body(app, form, host))
            .cancel(t(app, "Cancel", &[]))
            .action(submit)
    });
}

fn body(app: &App, form: &Form, host: &str) -> El {
    let machines = machines(app, host);
    let mut body = col().w_full().gap(14.0);
    let routes = linked::routes(app, host);
    let choices = batch_choices(app, host);
    if form.several || !machines.is_empty() || !routes.is_empty() {
        body = body.child(machine_select(app, form, &machines));
    }
    if form.machine.as_ref().is_some_and(|id| linked::is_linked(app, host, id)) {
        let words = "Already linked. Linking again renews it with the access you pick.";
        body = body.child(crate::note(app, t(app, words, &[])));
    }
    if form.several {
        // Keep an offline selection visible so it can still be unchecked.
        let mut choices = choices;
        for id in &form.selected {
            if !choices.contains(id) {
                choices.push(id.clone());
            }
        }
        for id in choices {
            let check = Toggle::new(
                format!("link-to-{id}"),
                target_label(app, form, &id),
                form.selected.contains(&id),
            )
            .disabled(form.busy)
            .on_change(move |app, on, tx| {
                let state = self::form(app);
                if on {
                    state.selected.insert(id.clone());
                } else {
                    state.selected.remove(&id);
                }
                state.reverse = false;
                tx.animated();
            })
            .checkbox(app);
            body = body.child(check);
        }
    } else if let Some(route) = through(app, form) {
        let via = machine::label(app, &route.via);
        body = body.child(crate::note(
            app,
            t(app, "Get a pairing code through {via}", &[("via", via.into())]),
        ));
    } else {
        if form.machine.as_ref().and_then(|id| address(app, id)).is_none() {
            let placeholder = "https://box.example.ts.net".to_owned();
            let address = field(
                app,
                ("link-address", "Address"),
                placeholder,
                &form.address,
                form.busy,
                address_field,
                submit,
            );
            let why = form.machine.as_ref().map(|id| {
                let words = "This app has no address for {label} that another machine can reach. Enter its https or Tailscale address.";
                let label = target_label(app,form,id);
                crate::note(app, t(app, words, &[("label", label.into())]))
            });
            body = body.child(col().w_full().gap(6.0).child(address).children(why));
        }
        if form.ask_code || !form.machine.as_ref().is_some_and(|id| can_mint(app, id)) {
            let placeholder = t(app, "From Sharing & access there, or t3 pair", &[]);
            body = body.child(field(
                app,
                ("link-code", "Pairing code"),
                placeholder,
                &form.code,
                form.busy,
                code_field,
                submit,
            ));
        }
    }
    if can_reverse(app, form) {
        let label =
            t(app, "Also link back to {source}", &[("source", machine::label(app, host).into())]);
        body = body.child(
            Toggle::new("link-back", label, form.reverse)
                .disabled(form.busy)
                .on_change(|app, on, tx| {
                    self::form(app).reverse = on;
                    tx.animated();
                })
                .checkbox(app),
        );
    }
    body.child(access_select(app, form))
        .children(form.errors.iter().map(|error| crate::note(app, error.clone()).role("alert")))
}

fn machine_select(app: &App, form: &Form, machines: &[EnvironmentId]) -> El {
    let host = form.host.as_deref().unwrap_or_default();
    const SEVERAL: &str = "link-several";
    let label = t(app, "Machine", &[]);
    let mut select = Select::new("link-machine", label.clone())
        .current(if form.several { SEVERAL } else { form.machine.as_deref().unwrap_or(ANOTHER) })
        .fill_width()
        .disabled(form.busy)
        .on_change(|app, id, tx| {
            let host = app.get::<Connections>().link.host.as_deref().unwrap_or_default();
            let picked = linked::routes(app, host).into_iter().find(|route| &*route.target == id);
            let form = self::form(app);
            form.picked_label = picked.map(|route| route.label);
            form.several = id == SEVERAL;
            form.machine = (id != ANOTHER && !form.several).then(|| id.into());
            form.reverse = false;
            form.address = TextEdit::default();
            form.errors.clear();
            form.selected.clear();
            form.ask_code = false;
            form.code = TextEdit::default();
            tx.animated();
        });
    for id in machines {
        select = select.option(id.to_string(), machine::label(app, id).to_owned());
    }
    for route in linked::routes(app, host) {
        if !machines.contains(&route.target) {
            let via = machine::label(app, &route.via);
            select = select.option(route.target.to_string(), format!("{} · {via}", route.label));
        }
    }
    if form.several || batch_choices(app, host).len() > 1 {
        select = select.option(SEVERAL, t(app, "Link several…", &[]));
    }
    let select = select.option(ANOTHER, t(app, "Another address…", &[]));
    t3_ui::labelled(app, label, select.build(app), None)
}

fn access_select(app: &App, form: &Form) -> El {
    let label = t(app, "What agents here may do there", &[]);
    let options = ACCESS.iter().map(|access| {
        SelectOption::new(access.id, access_label(app, access.id)).detail(t(
            app,
            access.detail,
            &[],
        ))
    });
    let select = Select::new("link-access", label.clone())
        .items(options)
        .current(form.access.unwrap_or(SUPERVISED))
        .fill_width()
        .disabled(form.busy)
        .on_change(|app, id, tx| {
            form_access(app, id);
            tx.animated();
        })
        .build(app);
    let words = "An agent never gets more access there than its own mode here. Below full access, it can change only threads this link started, not that machine's own threads, projects or settings.";
    let note = crate::note(app, t(app, words, &[]));
    col().w_full().gap(6.0).child(t3_ui::labelled(app, label, select, None)).child(note)
}

fn form_access(app: &mut App, id: &str) {
    form(app).access = ACCESS.iter().map(|access| access.id).find(|known| *known == id);
}

fn submit(app: &mut App, tx: &mut Tx) {
    let form = &app.get::<Connections>().link;
    let Some(host) = form.host.clone().filter(|_| !form.busy && is_ready(app, form)) else {
        return;
    };
    let reverse = form.reverse && can_reverse(app, form);
    let access = form.access.unwrap_or(SUPERVISED);
    let mut jobs = VecDeque::new();
    if form.several {
        for target in &form.selected {
            jobs.push_back(Job {
                host: host.clone(),
                target: Some(target.clone()),
                reverse,
                returning: false,
                access,
            });
        }
    } else {
        jobs.push_back(Job {
            host,
            target: form.machine.clone(),
            reverse,
            returning: false,
            access,
        });
    }
    let code = if !form.ask_code && form.machine.as_ref().is_some_and(|id| can_mint(app, id)) {
        String::new()
    } else {
        form.code.text.trim().to_owned()
    };
    let route = through(app, form);
    let form = self::form(app);
    form.busy = true;
    form.code = TextEdit::default();
    form.errors.clear();
    tx.animated();
    let mut batch = Batch { jobs, refresh: HashSet::new(), linked: Vec::new() };
    if let Some(route) = route {
        let payload = json!({"environmentId":route.target,"access":access});
        app.call(&route.via, "peerLinks.pairLink", payload, move |app, tx, result| {
            let job = batch.jobs.pop_front().unwrap();
            let Some(input) =
                result.ok().and_then(|reply| through_input(&reply, &route.target, access))
            else {
                self::form(app).ask_code = true;
                let reason = t(app, "Enter its address and a pairing code from it instead.", &[]);
                return batch.failed(app, tx, job, reason);
            };
            batch.link(app, job, input);
        });
    } else {
        batch.next(app, tx, code);
    }
}

fn through_input(reply: &Value, target: &str, access: &str) -> Option<Value> {
    if reply["type"] != "credential" || reply["environmentId"] != target {
        return None;
    }
    let urls = reply["urls"].as_array()?;
    let (first, others) = urls.split_first()?;
    let code = reply["credential"].as_str().filter(|code| !code.is_empty())?;
    Some(json!({
        "url": first.as_str()?,
        "alternateUrls": others,
        "expectedLabel": reply["label"].as_str()?,
        "expectedEnvironmentId": target,
        "pairingCode": code,
        "access": access,
    }))
}

struct Job {
    host: EnvironmentId,
    target: Option<EnvironmentId>,
    reverse: bool,
    returning: bool,
    access: &'static str,
}

impl Job {
    fn accepts(&self, reply: &Value) -> bool {
        reply["environmentId"].as_str().is_some_and(|id| {
            !id.is_empty()
                && id != self.host.as_ref()
                && self.target.as_deref().is_none_or(|target| id == target)
        })
    }

    fn reverse_job(&self) -> Option<Self> {
        if !self.reverse || self.returning {
            return None;
        }
        Some(Self {
            host: self.target.clone()?,
            target: Some(self.host.clone()),
            reverse: false,
            returning: true,
            access: self.access,
        })
    }
}

// Transport and decoding errors can include the entire request, including the code.
fn failure_label(error: &t3_core::RpcError) -> &'static str {
    if let t3_core::RpcError::Failed(value) = error {
        if value["answeredAs"].is_string() {
            return "Another environment answered";
        }
        match value["reason"].as_str() {
            Some("unreachable" | "not_a_t3_environment") => return "Unreachable",
            Some("pairing_rejected" | "expired") => return "Pairing code refused",
            Some("self") => return "That address is this environment.",
            _ => {}
        }
    }
    "Could not link the environment"
}

struct Batch {
    jobs: VecDeque<Job>,
    refresh: HashSet<EnvironmentId>,
    linked: Vec<String>,
}

impl Batch {
    // Ask for each one-use credential only when the previous machine is finished.
    fn next(mut self, app: &mut App, tx: &mut Tx, code: String) {
        let Some(job) = self.jobs.pop_front() else {
            for host in self.refresh {
                linked::refresh(app, &host);
            }
            let form = form(app);
            form.busy = false;
            if form.errors.is_empty() || (!form.several && !self.linked.is_empty()) {
                let errors = std::mem::take(&mut form.errors);
                t3_ui::close(app, tx, DIALOG);
                let title = t(app, "Linked {label}", &[("label", self.linked.join(", ").into())]);
                let toast = if errors.is_empty() {
                    Toast::success(title)
                } else {
                    Toast::warning(title).description(errors.join("\n")).persistent()
                };
                t3_ui::toast(app, tx, toast);
            }
            tx.animated();
            return;
        };
        let form = &app.get::<Connections>().link;
        let known = job.target.as_ref().and_then(|id| address(app, id));
        if !machine::may(app, &job.host, "access:write")
            || (form.several || job.returning)
                && !job.target.as_ref().is_some_and(|id| {
                    known.is_some() && can_mint(app, id) && linked::unlinked(app, &job.host, id)
                })
        {
            return self.failed(app, tx, job, t(app, "Could not link the environment", &[]));
        }
        let mut input =
            json!({"url":known.as_deref().unwrap_or(form.address.text.trim()),"access":job.access});
        if let Some(id) = &job.target {
            input["expectedLabel"] = target_label(app, form, id).into();
            input["expectedEnvironmentId"] = id.to_string().into();
        }
        if !code.is_empty() {
            input["pairingCode"] = code.into();
            return self.link(app, job, input);
        }
        let Some(target) = job.target.clone() else {
            return self.failed(app, tx, job, t(app, "Could not link the environment", &[]));
        };
        mint_link_code(app, &target, job.access, move |app, tx, result| match result {
            Ok(code) => {
                input["pairingCode"] = code.into();
                self.link(app, job, input);
            }
            Err(error) => {
                if job.returning || self::form(app).several {
                    let reason = t(app, "Could not get a pairing code there", &[]);
                    return self.failed(app, tx, job, reason);
                }
                self::form(app).ask_code = true;
                self.failed(app, tx, job, error);
            }
        });
    }

    fn link(mut self, app: &App, job: Job, input: Value) {
        app.call(&job.host.clone(), "peerLinks.link", input, move |app, tx, result| {
            // A lost reply does not mean the server failed to save the link.
            self.refresh.insert(job.host.clone());
            let reply = match result {
                Ok(reply) if job.accepts(&reply) => reply,
                Ok(_) => {
                    return self.failed(app, tx, job, t(app, "Another environment answered", &[]));
                }
                Err(error) => return self.failed(app, tx, job, t(app, failure_label(&error), &[])),
            };
            if !job.returning {
                self.linked.push(reply["label"].as_str().unwrap_or_default().to_owned());
            }
            if let Some(target) = &job.target {
                form(app).selected.remove(target);
            }
            if let Some(reverse) = job.reverse_job() {
                self.jobs.push_front(reverse);
            }
            self.next(app, tx, String::new());
        });
    }

    fn failed(self, app: &mut App, tx: &mut Tx, job: Job, reason: String) {
        let label = job
            .target
            .as_ref()
            .map(|id| target_label(app, &app.get::<Connections>().link, id))
            .unwrap_or_default();
        let host = machine::label(app, &job.host);
        let message =
            if label.is_empty() { reason } else { format!("{host} → {label}: {reason}") };
        form(app).errors.push(message);
        self.next(app, tx, String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_target_links_back_only_once_and_only_to_the_source() {
        for target in ["studio", "workshop"] {
            let job = Job {
                host: "office".into(),
                target: Some(target.into()),
                reverse: true,
                returning: false,
                access: SUPERVISED,
            };
            assert!(!job.accepts(&json!({"environmentId":"office"})));
            assert!(!job.accepts(&json!({"environmentId":"another"})));
            assert!(job.accepts(&json!({"environmentId":target})));
            let back = job.reverse_job().unwrap();
            assert_eq!(back.host.as_ref(), target);
            assert_eq!(back.target.as_deref(), Some("office"));
            assert!(back.reverse_job().is_none());
        }
        let error = t3_core::RpcError::Defect(json!({"message":"raw request"}));
        assert_eq!(failure_label(&error), "Could not link the environment");
    }

    #[test]
    fn a_relay_can_only_supply_the_machine_that_was_picked() {
        let mut reply = json!({"type":"credential", "environmentId":"box", "label":"Workshop",
            "urls":["https://box.example","https://backup.example"],"credential":"once"});
        let input = through_input(&reply, "box", SUPERVISED).unwrap();
        assert_eq!(input["expectedEnvironmentId"], "box");
        assert_eq!(input["access"], SUPERVISED);
        assert_eq!(input["url"], "https://box.example");
        assert_eq!(input["alternateUrls"], json!(["https://backup.example"]));
        assert!(through_input(&reply, "other", SUPERVISED).is_none());
        reply["type"] = "unsupported".into();
        assert!(through_input(&reply, "box", SUPERVISED).is_none());
        reply["type"] = "credential".into();
        reply["urls"] = json!([]);
        assert!(through_input(&reply, "box", SUPERVISED).is_none());
    }
}
