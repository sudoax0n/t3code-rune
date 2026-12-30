//! Acknowledgements live on this device. A new session cannot hide its own arrival elsewhere.

use std::collections::HashMap;

use rune::Tx;
use t3_core::{App, EnvironmentId};
use t3_prefs::{server, t, t_in, ui_state};
use t3_ui::Toast;

use super::{live, model::Client, show};

const KEY: &str = "connect-device-notice";

#[derive(Default)]
pub(super) struct Notice {
    pub(super) hosts: Vec<(EnvironmentId, i64)>,
    pub(super) devices: HashMap<String, Client>,
}

impl Notice {
    /// Use the machine's clock. Start silently on the first snapshot, even when it is empty.
    pub(super) fn watch(&mut self, env: &live::Env, seen: Option<i64>) -> Option<i64> {
        if !env.can_write {
            return None;
        }
        let devices = env.lists?.connect_devices.as_ref()?;
        let latest = devices.iter().filter_map(|device| device.approved_at).max().unwrap_or(0);
        let Some(seen) = seen else { return Some(latest) };
        if latest <= seen {
            return None;
        }
        if env.approval_required {
            return Some(latest);
        }
        self.hosts.push((env.id.clone(), latest));
        for device in devices.iter().filter(|d| d.approved_at.is_some_and(|at| at > seen)) {
            let client = device.client.clone().unwrap_or_default();
            self.devices
                .entry(device.proof_key_thumbprint.clone())
                .and_modify(|known| {
                    if known.ip_address != client.ip_address {
                        known.ip_address = None;
                    }
                })
                .or_insert(client);
        }
        None
    }
}

pub(super) fn start(app: &mut App, id: &EnvironmentId, latest: i64) {
    let key = format!("access.seen.{id}");
    if ui_state::get::<i64>(app, &key).is_none() {
        ui_state::set(app, &key, &latest);
    }
}

fn mark(app: &mut App, targets: &[(EnvironmentId, i64)]) {
    for (id, latest) in targets {
        let key = format!("access.seen.{id}");
        if ui_state::get::<i64>(app, &key).is_none_or(|old| old < *latest) {
            ui_state::set(app, &key, latest);
        }
    }
}

pub fn refresh(app: &mut App, tx: &mut Tx) {
    let mut notice = Notice::default();
    let mut quiet = Vec::new();
    for mut env in live::environments(app) {
        let Some(required) = server::confirmed_bool(app, &env.id, "requireConnectDeviceApproval")
        else {
            continue;
        };
        env.approval_required = required;
        let seen = ui_state::get(app, &format!("access.seen.{}", env.id));
        if let Some(latest) = notice.watch(&env, seen) {
            quiet.push((env.id, latest));
        }
    }
    mark(app, &quiet);
    let Some((id, _)) = notice.hosts.first() else {
        if t3_ui::is_toast_shown(app, KEY) {
            t3_ui::dismiss_toast(app, tx, KEY);
        }
        return;
    };
    let review = id.clone();
    let title = if notice.hosts.len() == 1 {
        let label = crate::machine::label(app, id);
        t(app, "New device signed in to {environmentLabel}", &[("environmentLabel", label.into())])
    } else {
        t(
            app,
            "New device signed in to {count} environments",
            &[("count", notice.hosts.len().into())],
        )
    };
    let product = ("product", "T3 Connect".into());
    let words = if notice.devices.len() == 1 {
        let client = notice.devices.values().next().unwrap();
        let mut parts = Vec::new();
        for part in
            [&client.label, &client.os, &client.browser, &client.ip_address].into_iter().flatten()
        {
            if !part.is_empty() && !parts.contains(&part.as_str()) {
                parts.push(part.as_str());
            }
        }
        let device =
            if parts.is_empty() { t(app, "Unknown device", &[]) } else { parts.join(" · ") };
        t(
            app,
            "{device} connected through {product}. Not you? Review it.",
            &[("device", device.into()), product],
        )
    } else {
        t(
            app,
            "{count} devices connected through {product}. Not you? Review them.",
            &[("count", notice.devices.len().into()), product],
        )
    };
    let label = t_in(app, "verb, opens the device in settings", "Review", &[]);
    let toast = Toast::warning(title)
        .key(KEY)
        .persistent()
        .description(words)
        .on_dismiss(move |app, _| mark(app, &notice.hosts))
        .action(label, move |app, tx| show(app, tx, &review));
    t3_ui::toast(app, tx, toast);
}
