//! Checking providers again and installing newer versions of them.

pub mod review;

use std::collections::{HashMap, HashSet};

use rune::{El, Tx, col, el, row, text};
use rune_kit::Placement;
use serde_json::{Value, json};
use t3_core::{App, EnvironmentId};
use t3_prefs::server::{self, ServerProvider};
use t3_prefs::{now_ms, parse_time, t, tr};
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, Popover, Toast, copy_button, font, icon, toast};

use crate::instances::{Target, driver_label};
use crate::status::{Advisory, UpdateState, advisory, update_state};

#[derive(Default)]
pub struct Updates {
    /// Asked for, not answered yet.
    running: HashSet<Target>,
    refreshing: HashSet<EnvironmentId>,
    /// When a person last asked for a check that the server answered.
    refreshed: HashMap<EnvironmentId, i64>,
    review: review::Review,
    all: Option<Batch>,
    /// By machine, for a run that updates more than providers.
    by_machine: HashMap<EnvironmentId, Batch>,
}

/// Updates that are reported together, such as one press on "Update all".
#[derive(Default)]
struct Batch {
    waiting: usize,
    updated: HashSet<String>,
    notes: Vec<String>,
    failures: Vec<String>,
}

impl Batch {
    fn of(waiting: usize) -> Self {
        Self { waiting, ..Self::default() }
    }

    /// Takes how one update of `label` ended. True after the last one.
    fn add(&mut self, label: &str, driver: String, outcome: Outcome) -> bool {
        self.waiting -= 1;
        match outcome {
            Ok(note) => {
                self.updated.insert(driver);
                self.notes.extend(note.map(|note| format!("{label}: {note}")));
            }
            Err(why) => self.failures.push(format!("{label}: {why}")),
        }
        self.waiting == 0
    }
}

/// Maybe a note about restarting, or why it failed.
type Outcome = Result<Option<String>, String>;

/// Emitted when every update that [`update_machine`] started has ended.
pub struct MachineUpdated {
    pub environment: EnvironmentId,
    pub updated: HashSet<String>,
    pub failures: Vec<String>,
}

fn can_manage(app: &App, env: &str) -> bool {
    t3_settings_connections::permission(app, env, "providers:manage") == Some(true)
}

fn refresh(app: &mut App, env: &EnvironmentId, reload_secrets: bool) {
    if !app.get_mut::<Updates>().refreshing.insert(env.clone()) {
        return;
    }
    let asked = env.clone();
    let mut payload = json!({ "refreshModels": true });
    if reload_secrets {
        payload["reloadSecrets"] = true.into();
    }
    app.call(env, "server.refreshProviders", payload, move |app, tx, reply| {
        let updates = app.get_mut::<Updates>();
        if !updates.refreshing.remove(&asked) {
            return;
        }
        if reply.is_ok() {
            updates.refreshed.insert(asked.clone(), now_ms());
        }
        if t3_ui::is_open(app, review::KEY) {
            review::checked(app, asked, reply);
        } else if reload_secrets && let Err(error) = reply {
            toast(
                app,
                tx,
                Toast::error(t!(app, "Could not refresh providers")).description(error.to_string()),
            );
        }
        tx.animated();
    });
}

/// Ask each connected server where we can manage providers for a fresh version check.
pub fn check_all(app: &mut App, tx: &mut Tx) {
    let connected: Vec<EnvironmentId> = app.environments.keys().cloned().collect();
    for env in connected {
        if can_manage(app, &env) {
            refresh(app, &env, false);
        }
    }
    tx.animated();
}

/// Whether some server is looking for newer providers.
pub fn is_checking(app: &App) -> bool {
    app.try_get::<Updates>().is_some_and(|updates| !updates.refreshing.is_empty())
}

pub fn forget(app: &mut App, env: &EnvironmentId) {
    let updates = app.get_mut::<Updates>();
    updates.refreshing.remove(env);
    updates.review.checks.remove(env);
    updates.running.retain(|target| target.env != *env);
}

/// When the providers of an environment were last looked at.
pub fn checked_at(app: &App, env: &str) -> Option<i64> {
    let reported = server::providers(app, env).iter().filter_map(|p| parse_time(&p.checked_at));
    reported.chain(app.get::<Updates>().refreshed.get(env).copied()).max()
}

pub fn refresh_button(app: &App, env: &EnvironmentId, compact: bool) -> El {
    let refreshing = app.get::<Updates>().refreshing.contains(env);
    let tip = t!(app, "Refresh provider status");
    let label = if refreshing {
        t!(app, "Checking…")
    } else if let Some(at) = checked_at(app, env) {
        t!(app, "Checked {time}", time = tr(app).ago(at, now_ms()))
    } else {
        tip.clone()
    };
    let to = env.clone();
    let button = if compact {
        Button::icon(Icon::RefreshCw, tip.clone())
    } else {
        Button::new(label).lead(Icon::RefreshCw)
    };
    button
        .key("providers-refresh")
        .size(ButtonSize::Xs)
        .kind(ButtonKind::GhostMuted)
        .tooltip(tip)
        .disabled(refreshing)
        .on_press(move |app, _| refresh(app, &to, true))
        .build(app)
}

pub fn is_running(app: &App, target: &Target, provider: &ServerProvider) -> bool {
    app.get::<Updates>().running.contains(target)
        || matches!(update_state(provider), UpdateState::Running(_))
}

/// What to say while an update runs.
pub fn progress(app: &App, target: &Target, provider: &ServerProvider) -> Option<String> {
    let starting = || t!(app, "Starting update");
    match update_state(provider) {
        UpdateState::Running(message) => Some(message.unwrap_or_else(starting)),
        _ => app.get::<Updates>().running.contains(target).then(starting),
    }
}

fn run(app: &mut App, target: &Target, driver: &str, version: Option<&str>) {
    if !can_manage(app, &target.env) || app.get::<Updates>().running.contains(target) {
        return;
    }
    let name = driver_label(driver).to_owned();
    ask(app, target, driver, version, move |app, tx, reply| {
        if let Err(why) = reply {
            let title = t!(app, "Could not update {provider}", provider = name);
            toast(app, tx, Toast::error(title).description(why.to_string()));
        }
    });
}

fn ask(
    app: &mut App,
    target: &Target,
    driver: &str,
    version: Option<&str>,
    reply: impl FnOnce(&mut App, &mut Tx, Result<Value, t3_core::RpcError>) + Send + 'static,
) {
    let mut payload = json!({ "provider": driver, "instanceId": *target.id });
    if let Some(version) = version {
        payload["targetVersion"] = version.into();
    }
    app.get_mut::<Updates>().running.insert(target.clone());
    let to = target.clone();
    app.call(&target.env, "server.updateProvider", payload, move |app, tx, result| {
        app.get_mut::<Updates>().running.remove(&to);
        reply(app, tx, result);
    });
}

/// The button that installs what an advisory asks for.
pub fn action(
    app: &App,
    target: &Target,
    provider: &ServerProvider,
    advisory: &Advisory,
    place: &str,
) -> Option<El> {
    if !advisory.runnable || !can_manage(app, &target.env) {
        return None;
    }
    let running = is_running(app, target, provider);
    let label = if running { t!(app, "Updating") } else { advisory.action(app) };
    let (to, driver, version) = (target.clone(), provider.driver.clone(), advisory.target.clone());
    let mut button = Button::new(label)
        .key(target.key(&format!("update-{place}")))
        .size(ButtonSize::Sm)
        .disabled(running)
        .on_press(move |app, _| run(app, &to, &driver, version.as_deref()));
    if place == "popover" {
        button = button.primary().fill_width();
    }
    let c = &app.colors;
    let (line, color) = match update_state(provider) {
        _ if running => (progress(app, target, provider), c.text_muted),
        UpdateState::Problem(why) => (Some(why), c.error),
        _ => (None, c.text_muted),
    };
    let line = line.map(|line| text(line).font(font::SMALL).color(color).wrap().role("status"));
    Some(col().w_full().gap(6.0).items_start().child(button.build(app)).children(line))
}

/// The mark beside a version, with what is wrong and how to fix it behind it.
pub fn advisory_mark(
    app: &App,
    target: &Target,
    provider: &ServerProvider,
    enabled: bool,
    place: &str,
) -> Option<El> {
    let c = &app.colors;
    let advice = advisory(provider, enabled)?;
    let strong = advice.is_strong();
    let running = is_running(app, target, provider);
    let title = advice.title(app);
    let mark = match (running, strong) {
        (true, _) => Icon::LoaderCircle,
        (_, true) => Icon::TriangleAlert,
        _ => Icon::CircleArrowUp,
    };
    let trigger = row()
        .w(20.0)
        .h(20.0)
        .center()
        .radius(6.0)
        .hover_fill(c.hover())
        .focusable(true)
        .focus_ring(1.5, 0.0, c.focus)
        .role("button")
        .label(title.clone())
        .help(if running { t!(app, "Updating") } else { title.clone() })
        .child(icon(mark, 14.0).color(if strong && !running { c.attention } else { c.link }));
    let key = target.key(&format!("advisory-{place}"));
    let popover = Popover::new(key.clone())
        .label(title.clone())
        .placement(Placement::BottomEnd)
        .width(320.0)
        .build(app, trigger, || {
            let detail = text(advice.detail(app))
                .font(font::SMALL)
                .color(if strong { c.attention } else { c.text_muted })
                .wrap();
            let words = col()
                .w_full()
                .gap(2.0)
                .child(text(title.clone()).font(font::BODY_MEDIUM).color(c.text).wrap())
                .child(detail);
            let run = action(app, target, provider, &advice, "popover");
            let or = (run.is_some() && advice.command.is_some()).then(|| {
                let line = || el().h(1.0).grow(1.0).fill(c.hairline);
                let words = text(t!(app, "or, update manually using"));
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(line())
                    .child(words.font(font::TINY).color(c.text_muted))
                    .child(line())
            });
            let command = advice.command.clone().map(|command| {
                let shown = text(command.clone()).font(font::MONO).color(c.text).truncate();
                let key = format!("{key}-copy");
                let label = t!(app, "Copy command");
                row()
                    .w_full()
                    .h(30.0)
                    .pl(10.0)
                    .pr(3.0)
                    .gap(4.0)
                    .items_center()
                    .radius(7.0)
                    .border(1.0, c.hairline)
                    .fill(c.code_background)
                    .child(shown.grow(1.0).w(0.0))
                    .child(copy_button(app, &key, &label, ButtonSize::Xs, move |_| command.clone()))
            });
            col().w_full().gap(12.0).child(words).children(run).children(or).children(command)
        });
    Some(popover)
}

/// The providers of an environment that "Update all" can bring up to date, one per driver.
fn updatable(providers: &[ServerProvider]) -> Vec<&ServerProvider> {
    let behind: Vec<_> = providers
        .iter()
        .filter(|p| {
            let Some(release) = p.rest.get("versionAdvisory") else { return false };
            let latest =
                p.rest.get("compatibilityAdvisory").and_then(|a| a["latestVersionStatus"].as_str());
            p.enabled
                && p.installed
                && !matches!(latest, Some("broken" | "unsupported"))
                && release["status"] == "behind_latest"
                && release["latestVersion"].as_str().is_some_and(|v| !v.trim().is_empty())
        })
        .collect();
    let mut chosen: Vec<&ServerProvider> = Vec::new();
    for &provider in &behind {
        match chosen.iter_mut().find(|other| other.driver == provider.driver) {
            // The instance named after its driver speaks for the others.
            Some(other) if provider.instance_id == provider.driver => *other = provider,
            Some(_) => {}
            None => chosen.push(provider),
        }
    }
    chosen.retain(|provider| {
        // A driver installed in two ways needs two updates, so it is left to its own button.
        let command = &provider.rest["versionAdvisory"]["updateCommand"];
        behind.iter().filter(|p| p.driver == provider.driver).all(|p| {
            let release = &p.rest["versionAdvisory"];
            release["canUpdate"] == true
                && release["checkFailed"] != true
                && release["updateCommand"] == *command
                && !matches!(update_state(p), UpdateState::Running(_))
        })
    });
    chosen
}

fn available<'a>(app: &'a App, env: &str) -> Vec<&'a ServerProvider> {
    let Some((env, _)) = app.environments.get_key_value(env) else { return Vec::new() };
    if !can_manage(app, env) {
        return Vec::new();
    }
    updatable(server::providers(app, env))
        .into_iter()
        .filter(|p| !is_running(app, &Target::new(env, &p.instance_id), p))
        .collect()
}

/// The names of the providers [`update_machine`] would update.
pub fn outdated<'a>(app: &'a App, env: &str) -> Vec<&'a str> {
    let found = available(app, env).into_iter();
    found.map(|provider| driver_label(&provider.driver)).collect()
}

/// Updates the providers of one machine, and emits [`MachineUpdated`] at the end instead of showing
/// a notice. False when there is nothing to update.
pub fn update_machine(app: &mut App, env: &EnvironmentId) -> bool {
    let found: Vec<_> = available(app, env)
        .into_iter()
        .map(|p| (Target::new(env, &p.instance_id), p.driver.clone()))
        .collect();
    if found.is_empty() || app.get::<Updates>().by_machine.contains_key(env) {
        return false;
    }
    let machine = t3_settings_connections::environment_label(app, env).to_owned();
    app.get_mut::<Updates>().by_machine.insert(env.clone(), Batch::of(found.len()));
    for (target, driver) in found {
        let to = target.clone();
        let label = format!("{machine} · {}", driver_label(&driver));
        ask(app, &target, &driver.clone(), None, move |app, tx, reply| {
            let outcome = outcome(app, &to, reply);
            let running = &mut app.get_mut::<Updates>().by_machine;
            let Some(batch) = running.get_mut(&to.env) else { return };
            if batch.add(&label, driver, outcome)
                && let Some(Batch { updated, failures, .. }) = running.remove(&to.env)
            {
                app.emit(tx, MachineUpdated { environment: to.env, updated, failures });
            }
        });
    }
    true
}

fn update_selected(app: &mut App, selected: &[(Target, String)]) {
    if selected.is_empty() || app.get::<Updates>().all.is_some() {
        return;
    }
    app.get_mut::<Updates>().all = Some(Batch::of(selected.len()));
    for (target, driver) in selected {
        let to = target.clone();
        let machine = t3_settings_connections::environment_label(app, &to.env);
        let label = format!("{machine} · {}", driver_label(driver));
        let name = driver.clone();
        ask(app, target, driver, None, move |app, tx, reply| {
            let outcome = outcome(app, &to, reply);
            let running = &mut app.get_mut::<Updates>().all;
            let Some(batch) = running else { return };
            if batch.add(&label, name, outcome)
                && let Some(batch) = running.take()
            {
                report(app, tx, batch);
            }
        });
    }
}

/// What came of one update.
fn outcome(app: &App, target: &Target, reply: Result<Value, t3_core::RpcError>) -> Outcome {
    let reply = reply.map_err(|why| why.to_string())?;
    let providers = reply.get("providers").and_then(Value::as_array).into_iter().flatten();
    let mut providers = providers.filter(|provider| provider["instanceId"] == *target.id);
    let provider = providers.next().cloned();
    let state = provider.as_ref().map(|provider| &provider["updateState"]);
    if state.is_some_and(|state| state["status"] == "succeeded") {
        let provider = provider.and_then(|p| serde_json::from_value::<ServerProvider>(p).ok());
        return Ok(match provider.as_ref().map(update_state) {
            Some(UpdateState::NeedsRestart(note)) => Some(note),
            _ => None,
        });
    }
    let why = state.and_then(|state| state["message"].as_str()).map(str::to_owned);
    Err(why.unwrap_or_else(|| t!(app, "Provider update did not finish.")))
}

fn report(app: &mut App, tx: &mut Tx, batch: Batch) {
    let Batch { updated, notes, failures, .. } = batch;
    let count = updated.len();
    if failures.is_empty() {
        let (title, words) = if count == 1 {
            ("Provider updated", "New sessions will use the updated provider.")
        } else {
            (
                "{count, plural, one {{count} providers updated} other {{count} providers updated}}",
                "New sessions will use the updated providers.",
            )
        };
        let words = if notes.is_empty() { t!(app, words) } else { notes.join("\n") };
        let title = t!(app, title, count = count);
        toast(app, tx, Toast::success(title).description(words));
        return;
    }
    let total = failures.len() + count;
    let title = if failures.len() < total {
        let words = "{total, plural, one {{failed} of {total} provider update failed} other {{failed} of {total} provider updates failed}}";
        t!(app, words, total = total, failed = failures.len())
    } else if total == 1 {
        t!(app, "Provider update failed")
    } else {
        t!(app, "Provider updates failed")
    };
    let lines: Vec<String> = failures.into_iter().chain(notes).collect();
    toast(app, tx, Toast::error(title).description(lines.join("\n")));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str, driver: &str, command: &str) -> ServerProvider {
        serde_json::from_value(json!({
            "instanceId": id, "driver": driver, "enabled": true, "installed": true,
            "versionAdvisory": {
                "status": "behind_latest", "latestVersion": "2.0.0", "canUpdate": true,
                "updateCommand": command,
            },
        }))
        .unwrap()
    }

    #[test]
    fn update_all_takes_each_driver_once() {
        let providers = [
            provider("codex_work", "codex", "npm i -g codex"),
            provider("codex", "codex", "npm i -g codex"),
            provider("pi", "pi", "npm i -g pi"),
            provider("pi_2", "pi", "bun i -g pi"),
        ];
        let ids: Vec<&str> = updatable(&providers).iter().map(|p| p.instance_id.as_str()).collect();
        assert_eq!(ids, ["codex"], "pi is installed in two ways");
    }

    #[test]
    fn skip_unsafe_updates_and_busy_accounts_that_share_an_install() {
        let mut busy = provider("work", "codex", "npm");
        busy.rest.insert("updateState".into(), json!({ "status": "queued" }));
        let mut broken = provider("pi", "pi", "npm");
        broken
            .rest
            .insert("compatibilityAdvisory".into(), json!({ "latestVersionStatus": "broken" }));
        let mut manual = provider("kiro", "kiro", "brew");
        manual.rest["versionAdvisory"]["canUpdate"] = false.into();
        let mut missing = provider("opencode", "opencode", "npm");
        missing.installed = false;
        let mut disabled = provider("githubCopilot", "githubCopilot", "npm");
        disabled.enabled = false;
        let mut failed = provider("cursor", "cursor", "npm");
        failed.rest["versionAdvisory"]["checkFailed"] = true.into();
        let mut managed = provider("claudeAgent", "claudeAgent", "npm");
        managed.rest["versionAdvisory"]["updateCommand"] = Value::Null;
        let providers = [
            provider("codex", "codex", "npm"),
            busy,
            broken,
            manual,
            missing,
            disabled,
            failed,
            managed,
        ];
        let ready = updatable(&providers);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].driver, "claudeAgent");
    }

    #[test]
    fn report_a_failed_or_unchanged_instance_even_if_another_one_succeeded() {
        let target = Target::new(&"remote".into(), "work");
        for status in ["failed", "unchanged"] {
            let reply = json!({ "providers": [
                { "instanceId": "codex", "updateState": { "status": "succeeded" } },
                { "instanceId": "work", "updateState": { "status": status, "message": "Still behind" } },
            ] });
            let result = outcome(&App::default(), &target, Ok(reply));
            assert_eq!(result, Err("Still behind".into()));
        }
    }
}
