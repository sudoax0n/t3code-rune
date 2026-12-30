//! What is left of a plan's allowance for a model, and whether it is used up, so a new thread
//! starts on the fallback.

use serde::Deserialize;
use t3_prefs::parse_time;
use t3_prefs::server::{AuthStatus, ServerProvider};
use t3_prefs::types::ModelSelection;

use crate::catalog::Catalog;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    label: String,
    used_percent: Option<f64>,
    #[serde(default)]
    overage_allowed: bool,
    resets_at: Option<String>,
    model_ids: Option<Vec<String>>,
    provider_ids: Option<Vec<String>>,
}

/// The project's default model, or the fallback while the default's allowance is used up.
pub fn within_limits(
    catalog: &Catalog,
    default: ModelSelection,
    fallback: Option<&ModelSelection>,
    now: i64,
) -> ModelSelection {
    let usable = |it: &&ModelSelection| {
        catalog.entry(&it.instance_id).is_some_and(|entry| {
            entry.is_usable()
                && entry.it.enabled
                && entry.it.installed
                && entry.it.auth.status != AuthStatus::Unauthenticated
        })
    };
    match fallback.filter(usable) {
        Some(fallback)
            if used_up(catalog, &default, now).is_some()
                && used_up(catalog, fallback, now).is_none() =>
        {
            fallback.clone()
        }
        _ => default,
    }
}

/// An allowance with nothing left in it.
#[derive(Debug, PartialEq)]
pub struct UsedUp {
    pub resets_at: Option<i64>,
}

/// The allowance that keeps a model from being used now.
pub fn used_up(catalog: &Catalog, it: &ModelSelection, now: i64) -> Option<UsedUp> {
    blocking(catalog.entry(&it.instance_id)?.it, &it.model, now)
}

/// The allowance a row of the picker shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub label: String,
    /// Percent.
    pub left: i64,
}

/// The session's allowance, or the week's for a plan without one. A figure from before a reset
/// says nothing about what is left now, so it does not count.
pub fn first(
    provider: &ServerProvider,
    windows: &[Window],
    model: &str,
    now: i64,
) -> Option<Limit> {
    let applies =
        |it: &Window| it.is_current(now) && it.is_for(model) && in_scope(provider, model, &it.id);
    let of_kind = |kind: &str| windows.iter().find(|it| it.kind == kind && applies(it));
    let window = of_kind("session").or_else(|| of_kind("weekly"))?;
    let left = (100.0 - window.used_percent?.clamp(0.0, 100.0)).round() as i64;
    Some(Limit { label: window.label.clone(), left })
}

pub fn windows(provider: &ServerProvider) -> Vec<Window> {
    let windows = provider.rest.get("usageLimits").and_then(|it| it.get("windows")?.as_array());
    windows.into_iter().flatten().filter_map(|window| Window::deserialize(window).ok()).collect()
}

impl Window {
    /// Whether it has not reset since it was read.
    fn is_current(&self, now: i64) -> bool {
        self.resets_at.as_deref().and_then(parse_time).is_none_or(|at| at > now)
    }

    /// Whether the server lets it count for `model`.
    fn is_for(&self, model: &str) -> bool {
        let maker = model.split('/').next().unwrap_or_default();
        self.model_ids.as_ref().is_none_or(|ids| ids.iter().any(|id| id == model))
            && self.provider_ids.as_ref().is_none_or(|ids| ids.iter().any(|id| id == maker))
    }
}

/// Whether the allowance `id` counts for `model`: some agents meter families of models apart.
fn in_scope(provider: &ServerProvider, model: &str, id: &str) -> bool {
    match provider.driver.as_str() {
        "claudeAgent" => {
            id.strip_prefix("seven_day_").is_none_or(|scope| token(model).contains(scope))
        }
        "antigravity" => {
            let listed = provider.models.iter().find(|it| it.aliases.iter().any(|it| it == model));
            let slug = listed.map_or(model, |it| it.slug.as_str());
            let family = slug.split_once('-').map(|(family, _)| family);
            !matches!(
                (id.split_once('-').map(|(pool, _)| pool), family),
                (Some("gemini"), Some("claude" | "gpt")) | (Some("3p"), Some("gemini"))
            )
        }
        "opencode" => !id.starts_with("go_") || model.starts_with("opencode-go/"),
        _ => true,
    }
}

fn blocking(provider: &ServerProvider, model: &str, now: i64) -> Option<UsedUp> {
    let windows = windows(provider);
    let has = |id: &str| windows.iter().any(|it| it.id == id);
    let driver = provider.driver.as_str();
    // Credits and extra spending only count on plans without allowances of their own.
    let ignored = match driver {
        "codex" if has("primary") || has("secondary") => "individual",
        "claudeAgent" if has("five_hour") || has("seven_day") => "monthly_spend",
        _ => "",
    };
    let used_up: Vec<&Window> = windows
        .iter()
        .filter(|it| {
            !it.overage_allowed && it.id != ignored && it.used_percent.unwrap_or(0.0) >= 100.0
        })
        .filter(|it| it.is_for(model))
        .filter(|it| it.is_current(now))
        .collect();
    let first = |blocks: &dyn Fn(&str) -> bool| used_up.iter().find(|it| blocks(&it.id));
    let out = |id: &str| used_up.iter().any(|it| it.id == id);
    let found = match driver {
        "cursor" => {
            let split = has("apiPercentUsed") && has("autoPercentUsed");
            let own =
                ["auto", "default", "grok", "composer"].iter().any(|it| model.starts_with(it));
            let blocks_all = !split && out("totalPercentUsed");
            let blocks_api = !own || out("autoPercentUsed");
            first(&|id| match id {
                "totalPercentUsed" => blocks_all,
                "apiPercentUsed" => !blocks_all && blocks_api,
                _ => false,
            })
        }
        _ => first(&|id| in_scope(provider, model, id)),
    };
    found.map(|it| UsedUp { resets_at: it.resets_at.as_deref().and_then(parse_time) })
}

fn token(name: &str) -> String {
    let mut token = String::new();
    for letter in name.to_lowercase().chars() {
        if letter.is_ascii_alphanumeric() {
            token.push(letter);
        } else if !token.ends_with('_') {
            token.push('_');
        }
    }
    token
}
