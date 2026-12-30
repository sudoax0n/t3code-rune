//! Review provider updates across connected machines before sending any install requests.

use std::collections::{HashMap, HashSet};

use rune::{El, Tx, col, row, text};
use serde::Deserialize;
use serde_json::Value;
use t3_core::{App, EnvironmentId, RpcError};
use t3_prefs::server::{self, ServerProvider};
use t3_prefs::t;
use t3_settings_connections::{environment_label, permission};
use t3_ui::{
    Button, ButtonKind, ButtonSize, Dialog, Icon, Toast, Toggle, agent_icon, close, font, open,
    toast,
};

use super::{Updates, available, check_all, is_checking, updatable, update_selected};
use crate::instances::{Target, driver_label};
use crate::status::{UpdateState, update_state, version_label};

pub(super) const KEY: &str = "provider-updates";

#[derive(Default)]
pub(super) struct Review {
    pub(super) checks: HashMap<EnvironmentId, Result<Vec<Entry>, String>>,
    skipped: HashSet<Target>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Entry {
    target: Target,
    driver: String,
    installed: Option<String>,
    latest: Option<String>,
    /// Only rows without a reason to skip can be selected.
    reason: Option<&'static str>,
}

impl Entry {
    fn new(env: &EnvironmentId, p: &ServerProvider, reason: Option<&'static str>) -> Self {
        let release = p.rest.get("versionAdvisory");
        let installed = p
            .rest
            .get("installedVersion")
            .and_then(Value::as_str)
            .or_else(|| release?["currentVersion"].as_str())
            .or(p.version.as_deref());
        Self {
            target: Target::new(env, &p.instance_id),
            driver: p.driver.clone(),
            installed: installed.map(str::to_owned),
            latest: release.and_then(|r| r["latestVersion"].as_str()).map(str::to_owned),
            reason,
        }
    }
}

fn entries(env: &EnvironmentId, providers: &[ServerProvider]) -> Vec<Entry> {
    let mut rows: Vec<_> =
        updatable(providers).into_iter().map(|p| Entry::new(env, p, None)).collect();
    for p in providers.iter().filter(|p| p.enabled && p.installed) {
        if rows.iter().any(|row| row.driver == p.driver) {
            continue;
        }
        let Some(release) = p.rest.get("versionAdvisory") else { continue };
        let reason = if matches!(update_state(p), UpdateState::Running(_)) {
            "Updating…"
        } else if release["checkFailed"] == true {
            "Check failed"
        } else if release["status"] == "current" {
            "Up to date"
        } else if release["status"] == "behind_latest" {
            "Review in provider settings"
        } else {
            "Latest version unknown"
        };
        rows.push(Entry::new(env, p, Some(reason)));
    }
    rows
}

// The config stream can lag the reply. Never offer cached updates after a failed check.
pub(super) fn checked(app: &mut App, env: EnvironmentId, reply: Result<Value, RpcError>) {
    #[derive(Deserialize)]
    struct Refreshed {
        providers: Vec<ServerProvider>,
    }
    let result = reply.map_err(|error| error.to_string()).and_then(|reply| {
        let result: Refreshed = serde_json::from_value(reply)
            .map_err(|_| t!(app, "Could not read provider versions."))?;
        let mut rows = entries(&env, &result.providers);
        for row in &mut rows {
            if app.get::<Updates>().running.contains(&row.target) {
                row.reason = Some("Updating…");
            }
        }
        Ok(rows)
    });
    app.get_mut::<Updates>().review.checks.insert(env, result);
}

pub fn button(app: &App) -> El {
    let running = app.get::<Updates>().all.is_some();
    let label = if running { t!(app, "Updating…") } else { t!(app, "Check for updates") };
    Button::new(label)
        .key("providers-check-updates")
        .lead(Icon::CircleArrowUp)
        .size(ButtonSize::Xs)
        .kind(ButtonKind::GhostMuted)
        .disabled(running)
        .on_press(|app, tx| {
            app.get_mut::<Updates>().review = Review::default();
            open(app, tx, KEY);
            check_all(app, tx);
        })
        .build(app)
}

pub fn dialog(app: &App) {
    Dialog::new(KEY, t!(app, "Provider updates")).alert().build(app, |mut dialog| {
        let updates = app.get::<Updates>();
        let review = &updates.review;
        let mut machines: Vec<_> = app.environments.keys().collect();
        machines.sort_by_key(|env| environment_label(app, env));
        let mut selected = Vec::new();
        let mut count = 0;
        let mut can_retry = false;
        let c = &app.colors;
        let note = |words: String| text(words).font(font::ROW).color(c.text_muted).wrap_anywhere();
        if machines.is_empty() {
            dialog = dialog.child(note(t!(app, "No connected devices")));
        }
        for env in machines {
            let title = text(environment_label(app, env).to_owned())
                .font(font::SMALL_MEDIUM)
                .color(c.text_muted)
                .wrap_anywhere();
            let group = col().key(env.to_string()).w_full().gap(6.0).child(title);
            let may = permission(app, env, "providers:manage");
            can_retry |= may == Some(true);
            let message = match (may, review.checks.get(env)) {
                (None, _) => note(t!(app, "Waiting for permissions…")),
                (Some(false), _) => note(t!(app, "You don’t have permission to manage providers.")),
                _ if updates.refreshing.contains(env) => note(t!(app, "Checking for updates…")),
                (_, None) => note(t!(app, "Not checked")),
                (_, Some(Err(why))) => {
                    note(t!(app, "Could not check for updates: {error}", error = why))
                        .color(c.error)
                }
                (_, Some(Ok(rows))) if rows.is_empty() => {
                    if server::settings(app, env).enable_provider_update_checks {
                        note(t!(app, "No provider updates available."))
                    } else {
                        note(t!(app, "Provider update checks are off."))
                    }
                }
                (_, Some(Ok(rows))) => {
                    let lines = rows.iter().map(|entry| {
                        let picked = !review.skipped.contains(&entry.target);
                        if entry.reason.is_none() {
                            count += 1;
                            if picked {
                                selected.push(entry.clone());
                            }
                        }
                        line(app, entry, picked)
                    });
                    dialog = dialog.child(group.children(lines));
                    continue;
                }
            };
            dialog = dialog.child(group.child(message));
        }
        let checking = is_checking(app);
        let cancel =
            Button::new(if count == 0 && !checking { t!(app, "Close") } else { t!(app, "Cancel") })
                .key("provider-updates-cancel")
                .autofocus()
                .on_press(|app, tx| close(app, tx, KEY));
        if can_retry {
            let check = Button::icon(Icon::RefreshCw, t!(app, "Check again"))
                .key("provider-updates-retry")
                .disabled(checking)
                .on_press(check_all);
            dialog = dialog.footer_lead(check.build(app));
        }
        dialog = dialog.action(cancel);
        if count > 0 {
            let label = match selected.len() {
                0 => t!(app, "Update"),
                n if n == count && n > 1 => t!(app, "Update all"),
                n => t!(app, "Update ({count})", count = n),
            };
            let update = Button::new(label)
                .key("provider-updates-confirm")
                .primary()
                .disabled(checking || selected.is_empty())
                .on_press(move |app, tx| confirm(app, tx, &selected));
            dialog = dialog.action(update);
        }
        dialog
    });
}

fn line(app: &App, entry: &Entry, picked: bool) -> El {
    let c = &app.colors;
    let name = driver_label(&entry.driver);
    let mut versions = entry.installed.as_deref().map(version_label).unwrap_or_default();
    if let Some(latest) = entry.latest.as_deref()
        && Some(latest) != entry.installed.as_deref()
    {
        if !versions.is_empty() {
            versions.push_str(" → ");
        }
        versions.push_str(&version_label(latest));
    }
    let right = if let Some(reason) = entry.reason {
        text(t!(app, reason)).font(font::SMALL).color(c.text_muted).wrap().shrink()
    } else {
        let to = entry.target.clone();
        Toggle::new(to.key("update"), format!("{name} {versions}"), picked)
            .hide_label()
            .on_change(move |app, on, tx| {
                let skipped = &mut app.get_mut::<Updates>().review.skipped;
                if on {
                    skipped.remove(&to);
                } else {
                    skipped.insert(to.clone());
                }
                tx.animated();
            })
            .checkbox(app)
    };
    let words = col()
        .grow(1.0)
        .w(0.0)
        .child(text(name.to_owned()).font(font::BODY_MEDIUM).color(c.text).wrap_anywhere())
        .child(text(versions).font(font::SMALL).color(c.text_muted).wrap_anywhere());
    row()
        .key(entry.target.key("version"))
        .w_full()
        .py(4.0)
        .gap(12.0)
        .items_center()
        .child(agent_icon(app, &entry.driver, 20.0))
        .child(words)
        .child(right)
}

fn confirm(app: &mut App, tx: &mut Tx, selected: &[Entry]) {
    if !t3_ui::is_open(app, KEY) || is_checking(app) || selected.is_empty() {
        return;
    }
    // A machine can disconnect, lose permission or change versions while the dialog is open.
    let mut targets = Vec::new();
    for entry in selected {
        let env = &entry.target.env;
        if !available(app, env).into_iter().any(|p| Entry::new(env, p, None) == *entry) {
            let title = t!(app, "Provider versions changed. Review the updates again.");
            toast(app, tx, Toast::info(title));
            check_all(app, tx);
            return;
        }
        targets.push((entry.target.clone(), entry.driver.clone()));
    }
    close(app, tx, KEY);
    update_selected(app, &targets);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_failed_recheck_replaces_the_previous_offer_on_that_machine_only() {
        let mut app = App::default();
        app.insert(Updates::default());
        let reply = json!({ "providers": [{
            "instanceId": "work", "driver": "claudeAgent", "enabled": true, "installed": true,
            "version": "1.0", "installedVersion": "1.1",
            "versionAdvisory": { "status": "behind_latest", "latestVersion": "1.2", "canUpdate": true }
        }] });
        checked(&mut app, "one".into(), Ok(reply.clone()));
        checked(&mut app, "two".into(), Ok(reply));
        checked(&mut app, "one".into(), Err(RpcError::Disconnected("offline".into())));
        let checks = &app.get::<Updates>().review.checks;
        assert!(checks["one"].as_ref().unwrap_err().contains("offline"));
        let rows = checks["two"].as_ref().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, Target::new(&"two".into(), "work"));
        assert_eq!(rows[0].installed.as_deref(), Some("1.1"));
        assert_eq!(rows[0].latest.as_deref(), Some("1.2"));
        assert!(rows[0].reason.is_none());
    }
}
