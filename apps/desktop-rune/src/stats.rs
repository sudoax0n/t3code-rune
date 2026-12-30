//! One quiet line under the composer: speed, cache hits and how full the context is.
//!
//! Codex reports what the speed needs. Claude and Antigravity do not, so for those a small helper
//! outside the app leaves a file per session in the folder `T3_THREAD_STATS` names. Without the
//! variable the line shows what the server knows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use rune::{Color, El, Tx, row, text};
use serde_json::Value;
use t3_core::{App, ThreadRef};
use t3_prefs::{now_ms, tr};
use t3_store::{ContextUsage, ItemBody, ProviderThread, ProviderTurn, Status, Store, ThreadDetail};
use t3_ui::font;

const SAMPLES: usize = 10;
const TURNS: usize = 60;
/// The helper can write just after the turn's last event.
const READS: [Duration; 3] =
    [Duration::ZERO, Duration::from_millis(1_500), Duration::from_millis(5_000)];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Speed {
    now: f64,
    average: Option<f64>,
    /// Timed from what the server saw arrive, not by the agent.
    estimated: bool,
}

/// What the helper wrote for a session.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Native {
    speed: Option<Speed>,
    at: i64,
    cached: u64,
    prompt: u64,
}

impl Native {
    fn read(file: &Value) -> Option<Self> {
        let number = |name: &str| file.get(name).and_then(Value::as_f64).filter(|it| *it > 0.0);
        let count = |name: &str| file.get(name).and_then(Value::as_u64).unwrap_or_default();
        let estimated = file.get("estimate").and_then(Value::as_bool).unwrap_or_default();
        let speed = number("tps").map(|now| Speed { now, average: number("avg10"), estimated });
        let at = file.get("at").and_then(Value::as_i64)?;
        Some(Self { speed, at, cached: count("cached"), prompt: count("prompt") })
    }
}

/// Changes when the session has something new to read.
type Stamp = (i64, i64);

#[derive(Default)]
struct Stats {
    folder: Option<PathBuf>,
    sessions: RefCell<HashMap<String, (Stamp, Option<Native>)>>,
}

pub fn register(app: &mut App) {
    let folder = std::env::var_os("T3_THREAD_STATS").filter(|it| !it.is_empty());
    app.insert(Stats { folder: folder.map(PathBuf::from), ..Stats::default() });
}

pub fn bar(app: &App, thread: &ThreadRef) -> Option<El> {
    let detail = app.get::<Store>().detail(thread)?;
    let provider = detail.provider_thread()?;
    let turns = recent(detail, provider);
    let last = turns.first().copied();
    let native = native(app, provider, last)
        .filter(|native| last.is_some_and(|last| belongs(native, last, now_ms())));
    let speed = if &*provider.driver == "codex" {
        streamed(detail, &turns)
    } else {
        native.and_then(|native| native.speed)
    };
    let usage = last.and_then(|turn| turn.token_usage.as_ref());
    let cache = match native.filter(|it| &*provider.driver == "antigravity" && it.prompt > 0) {
        Some(native) => share(native.cached, native.prompt),
        None => usage.and_then(|it| share(it.cached_input_tokens?, it.input_tokens?)),
    };
    let context = usage.or(detail.context_usage());
    let context =
        context.and_then(|it| Some((it.used_tokens, it.max_tokens.filter(|it| *it > 0)?)));

    let c = &app.colors;
    let format = tr(app);
    let mut parts: Vec<Vec<(String, Color)>> = Vec::new();
    if let Some(speed) = speed {
        let about = if speed.estimated { "~" } else { "" };
        parts.push(vec![
            (format!("{about}{}", rounded(speed.now)), c.focus),
            (" tok/s".into(), c.text_faint),
        ]);
        if let Some(average) = speed.average {
            parts.push(vec![
                ("avg ".into(), c.text_faint),
                (format!("{about}{}", rounded(average)), c.text_muted),
            ]);
        }
    }
    if let Some(cache) = cache {
        let color = match cache {
            80.. => c.success,
            40.. => c.attention,
            _ => c.error,
        };
        parts.push(vec![("cache ".into(), c.text_faint), (format!("{cache}%"), color)]);
    }
    if let Some((used, max)) = context {
        let words = format!("{}/{}", format.context_tokens(used), format.context_tokens(max));
        parts.push(vec![("ctx ".into(), c.text_faint), (words, c.text_muted)]);
    }
    if parts.is_empty() {
        return None;
    }
    let style = font::TINY.mono();
    let mut line = row().key("thread-stats").w_full().h(22.0).pb(6.0).justify_center();
    for (index, part) in parts.into_iter().enumerate() {
        if index > 0 {
            line = line.child(text("  ·  ").font(style).color(c.text_faint));
        }
        line = line
            .children(part.into_iter().map(|(words, color)| text(words).font(style).color(color)));
    }
    Some(line)
}

fn rounded(speed: f64) -> String {
    if speed < 100.0 { format!("{speed:.1}") } else { format!("{speed:.0}") }
}

fn share(cached: u64, prompt: u64) -> Option<u64> {
    (prompt > 0 && cached <= prompt).then(|| (cached as f64 / prompt as f64 * 100.0).round() as u64)
}

/// The session's turns, newest first.
fn recent<'a>(detail: &'a ThreadDetail, provider: &ProviderThread) -> Vec<&'a ProviderTurn> {
    let turns = detail.provider_turns.iter().rev();
    let mut turns: Vec<_> =
        turns.filter(|turn| turn.provider_thread_id == provider.id).take(TURNS).collect();
    turns.sort_by_key(|turn| std::cmp::Reverse(turn.ordinal));
    turns
}

/// A reading from another run of the same session must not pass for this turn's.
fn belongs(native: &Native, last: &ProviderTurn, now: i64) -> bool {
    let started = last.started_at.map_or(i64::MAX, |at| at.0);
    native.at <= now + 60_000
        && native.at >= started.saturating_sub(3_000)
        && last.completed_at.is_none_or(|at| (native.at - at.0).abs() < 60_000)
}

/// Visible output over the time the final answer took to stream.
fn streamed(detail: &ThreadDetail, turns: &[&ProviderTurn]) -> Option<Speed> {
    let mut replies: HashMap<&str, (i64, i64)> = HashMap::new();
    for item in detail.items().rev() {
        if replies.len() == SAMPLES * 2 {
            break;
        }
        let ItemBody::AssistantMessage(message) = &item.body else { continue };
        let is_answer = message.phase.as_deref() == Some("final_answer")
            && item.parent_item_id.is_none()
            && item.status == Status::Completed;
        if let (true, Some(turn), Some(from), Some(to)) =
            (is_answer, &item.provider_turn_id, item.started_at, item.completed_at)
        {
            replies.entry(&**turn).or_insert((from.0, to.0));
        }
    }
    let model = turns.iter().find_map(|turn| turn.model.as_ref());
    let samples = turns
        .iter()
        .filter(|turn| &*turn.status == "completed" && turn.model.as_ref() == model)
        .filter_map(|turn| sample(turn.token_usage.as_ref()?, *replies.get(&*turn.id)?));
    let samples: Vec<_> = samples.take(SAMPLES).collect();
    let (tokens, seconds) = *samples.first()?;
    let all = samples.iter().fold((0.0, 0.0), |sum, it| (sum.0 + it.0, sum.1 + it.1));
    let average = (samples.len() > 1).then(|| all.0 / all.1);
    Some(Speed { now: tokens / seconds, average, estimated: true })
}

/// Tokens and seconds, unless the answer came in one piece or the usage is another request's.
fn sample(usage: &ContextUsage, (from, to): (i64, i64)) -> Option<(f64, f64)> {
    let seconds = (to - from) as f64 / 1_000.0;
    let hidden = usage.reasoning_output_tokens.unwrap_or_default();
    let tokens = usage.output_tokens?.checked_sub(hidden)? as f64;
    let same = (usage.updated_at?.0 - to).abs() < 3_000;
    (same && seconds >= 1.0 && tokens > 0.0 && tokens / seconds < 1_000.0)
        .then_some((tokens, seconds))
}

/// The last reading for the session. Asks for a new one when the turn has moved on.
fn native(app: &App, thread: &ProviderThread, last: Option<&ProviderTurn>) -> Option<Native> {
    let stats = app.try_get::<Stats>()?;
    let folder = stats.folder.as_ref()?;
    if !matches!(&*thread.driver, "claudeAgent" | "antigravity") {
        return None;
    }
    let id = thread.native_thread_ref.as_ref()?.get("nativeId")?.as_str()?;
    let last = last?;
    let updated = last.token_usage.as_ref().and_then(|usage| usage.updated_at);
    let stamp = (last.ordinal, updated.max(last.completed_at).map_or(0, |at| at.0));
    let session = format!("{}:{id}", thread.driver);
    let mut sessions = stats.sessions.borrow_mut();
    let known = sessions.get(&session).copied();
    let reading = known.and_then(|(_, reading)| reading);
    if known.is_none_or(|(old, _)| old != stamp) {
        sessions.insert(session.clone(), (stamp, reading));
        let file = folder.join(format!("{}.json", t3_backend::sha256_hex(&session)));
        for delay in READS {
            read_later(app, session.clone(), file.clone(), delay);
        }
    }
    reading
}

fn read_later(app: &App, session: String, file: PathBuf, delay: Duration) {
    let Some(handle) = app.handle.clone() else { return };
    let _ = rune::task::spawn_after("thread-stats", delay, move || {
        let bytes = std::fs::read(&file).ok();
        let file = bytes.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let Some(reading) = file.as_ref().and_then(Native::read) else { return };
        handle.update_if(move |app: &mut App, _: &mut Tx| {
            let sessions = app.get_mut::<Stats>().sessions.get_mut();
            let Some((_, known)) = sessions.get_mut(&session) else { return false };
            known.replace(reading) != Some(reading)
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use t3_store::Timestamp;

    fn usage(output: u64, hidden: u64, at: i64) -> ContextUsage {
        ContextUsage {
            output_tokens: Some(output),
            reasoning_output_tokens: Some(hidden),
            updated_at: Some(Timestamp(at)),
            ..ContextUsage::default()
        }
    }

    #[test]
    fn hidden_thinking_is_not_speed() {
        assert_eq!(sample(&usage(500, 100, 14_000), (10_000, 14_000)), Some((400.0, 4.0)));
    }

    #[test]
    fn an_answer_in_one_piece_has_no_speed() {
        assert_eq!(sample(&usage(500, 0, 10_046), (10_000, 10_046)), None);
        assert_eq!(sample(&usage(500, 0, 90_000), (10_000, 14_000)), None);
    }

    #[test]
    fn the_helpers_file_is_read_and_kept_to_its_turn() {
        let file = json!({ "tps": 94.2, "avg10": 88.0, "at": 5_000, "cached": 97, "prompt": 100 });
        let native = Native::read(&file).unwrap();
        assert_eq!(native.speed.unwrap().average, Some(88.0));
        assert_eq!(share(native.cached, native.prompt), Some(97));
        let turn = |started, completed| ProviderTurn {
            started_at: Some(Timestamp(started)),
            completed_at: Some(Timestamp(completed)),
            ..ProviderTurn::default()
        };
        assert!(belongs(&native, &turn(1_000, 5_100), 6_000));
        assert!(!belongs(&native, &turn(200_000, 210_000), 211_000));
    }
}
