//! A bot's tab above the chats: its pet where a thread has its project, the sign of what it wants,
//! and the card that opens under the pointer.

use rune::{Color, El, Tx, col, row, text};
use serde::{Deserialize, Serialize};
use t3_core::{App, EnvironmentId, ThreadRef};
use t3_prefs::{Arg, now_ms, t, t_in, tr, ui_state};
use t3_store::{Id, Store, ThreadStatus};
use t3_ui::{Icon, font, icon};

use crate::data::{self, BotRef, Bots, bots, state};
use crate::model::Bot;
use crate::rules::{self, BotStatus};
use crate::{copy, details, notices, pets, reply};

const KNOWN: &str = "bots.known";
/// About three lines of the card.
const LONGEST: usize = 120;

/// Who a chat belongs to. The list of bots goes with the connection to their server, and at launch
/// it has yet to come, so this is kept for the tabs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Known {
    environment: EnvironmentId,
    bot: Id,
    thread: Id,
    pub name: String,
    pet: Id,
}

/// What a tab says about its bot beside the name.
#[derive(Debug, PartialEq)]
pub enum Sign {
    /// What any thread in its place would say.
    Thread,
    /// `count` is of new messages, and 0 where the words say it all.
    News { color: Color, words: String, count: usize },
}

pub(crate) fn load(app: &App) -> Vec<Known> {
    ui_state::get(app, KNOWN).unwrap_or_default()
}

/// The bot whose chat `thread` is, also while its server is out of reach.
pub fn of<'a>(app: &'a App, thread: &ThreadRef) -> Option<&'a Known> {
    let known = &app.try_get::<Bots>()?.known;
    known.iter().find(|it| it.environment == thread.environment && it.thread == thread.thread)
}

/// Takes in a server's list. A server without one no longer has bots.
pub(crate) fn remember(app: &mut App, environment: &EnvironmentId) {
    let listed = bots(app).machines.get(environment).and_then(|it| it.bots.as_ref());
    let listed = listed.into_iter().flatten().map(|bot| Known {
        environment: environment.clone(),
        bot: bot.id.clone(),
        thread: bot.thread_id.clone(),
        name: bot.name.clone(),
        pet: bot.pet.clone(),
    });
    let others = bots(app).known.iter().filter(|it| it.environment != *environment).cloned();
    let known: Vec<Known> = others.chain(listed).collect();
    if bots(app).known != known {
        ui_state::set(app, KNOWN, &known);
        state(app).known = known;
    }
}

/// Lets a pet move once when its bot needs the person, fails or has something new. `Bots::looked`
/// has how each one was before; one seen for the first time has no news.
pub(crate) fn stir(app: &mut App, tx: &mut Tx) {
    let now: Vec<_> = data::all(app)
        .map(|(at, bot)| {
            let needs_you = rules::status(app, &at, bot) == BotStatus::NeedsYou;
            let failed = has_failed(app, &data::thread_of(&at, bot));
            let unread = rules::unread_of(app, &at, bot);
            (at, (needs_you, unread), failed)
        })
        .collect();
    let before = std::mem::take(&mut state(app).looked);
    for (at, (needs_you, unread), failed) in &now {
        let Some((needed_you, had)) = before.get(at) else { continue };
        let motion = match (needs_you & !needed_you, unread > had, failed) {
            (true, ..) => "needs-you",
            (_, true, true) => "oops",
            (_, true, false) => "happy",
            _ => continue,
        };
        pets::play(app, tx, at, motion);
    }
    state(app).looked = now.into_iter().map(|(at, look, _)| (at, look)).collect();
}

fn has_failed(app: &App, thread: &ThreadRef) -> bool {
    let status = app.get::<Store>().status(thread);
    matches!(status, ThreadStatus::Failed | ThreadStatus::Limited)
}

impl Known {
    fn at(&self) -> BotRef {
        BotRef { environment: self.environment.clone(), bot: self.bot.clone() }
    }

    fn thread(&self) -> ThreadRef {
        ThreadRef { environment: self.environment.clone(), thread: self.thread.clone() }
    }

    pub fn pet(&self, app: &App, size: f32) -> El {
        let at = self.at();
        if !pets::is_known(app, &self.environment, &self.pet) {
            // A pet of the person's own is drawn on the server.
            let mark = icon(Icon::Bot, 16.0).color(app.colors.text_muted);
            return row().size(size, size).center().child(mark);
        }
        let resting = data::bot(app, &at).map(|bot| rules::pet_state(app, &at, bot, false));
        let pet = pets::of_bot(app, &at, &self.pet, resting.as_deref().unwrap_or("idle"), size);
        if rules::is_offline(app, &at) { pet.opacity(0.5) } else { pet }
    }

    /// None while there is nothing to say.
    pub fn sign(&self, app: &App) -> Option<Sign> {
        let c = &app.colors;
        let at = self.at();
        let Some(bot) = data::bot(app, &at) else { return Some(Sign::Thread) };
        let status = rules::status(app, &at, bot);
        let unread = rules::unread_of(app, &at, bot);
        let news = |color, words, count| Some(Sign::News { color, words, count });
        match status {
            BotStatus::NeedsYou => {
                news(c.attention, copy::status(app, &at, &status).unwrap_or_default(), 0)
            }
            _ if unread > 0 && has_failed(app, &self.thread()) => {
                news(c.error, t_in(app, "thread status", "Failed", &[]), 0)
            }
            _ if unread > 0 => {
                let count = [("count", Arg::from(unread as i64))];
                news(c.accent, t(app, "{count} new", &count), unread)
            }
            BotStatus::Working { .. } | BotStatus::Offline => Some(Sign::Thread),
            BotStatus::Paused | BotStatus::Ready => None,
        }
    }

    /// What the pointer finds out by resting on the tab.
    pub fn card(&self, app: &App) -> El {
        let c = &app.colors;
        let at = self.at();
        let bot = data::bot(app, &at);
        let small = |words: String, color| text(words).font(font::SMALL).color(color);
        let status = bot.map_or(BotStatus::Offline, |bot| rules::status(app, &at, bot));
        let said = bot.and_then(|bot| bots(app).last_reply(&at, bot));
        let line = match self.sign(app) {
            // The accent is for fills. Words need its lighter form.
            Some(Sign::News { words, count: 1.., .. }) => Some((words, c.link)),
            Some(Sign::News { color, words, .. }) => Some((words, color)),
            _ => copy::status(app, &at, &status)
                .map(|words| (words, c.text_muted))
                .or_else(|| Some((tr(app).ago_short(said?.at.0, now_ms()), c.text_muted))),
        };
        let name = text(self.name.clone()).font(font::BODY_MEDIUM).color(c.text).truncate();
        let words = col().grow(1.0).w(0.0).child(name.shrink());
        let words = words.children(line.map(|(words, color)| small(words, color).truncate()));
        let head = row().w_full().gap(10.0).items_center().child(self.pet(app, 40.0)).child(words);
        let about = bot.and_then(|bot| match status {
            BotStatus::NeedsYou => notices::asked(&bot.asking.as_ref()?.notice),
            BotStatus::Working { .. } => None,
            _ if has_failed(app, &self.thread()) => {
                let failed = bot.recent_runs.iter().filter(|run| run.failure.is_some());
                let failure = failed.max_by_key(|run| run.at)?.failure.as_ref()?;
                Some(copy::failure(app, &at, bot, failure))
            }
            _ => said.map(|said| reply::preview(&said.text, LONGEST)),
        });
        let about = about.filter(|words| !words.is_empty());
        let about = about.map(|words| small(words, c.text_prose).wrap().max_lines(3));
        let runs =
            matches!(status, BotStatus::NeedsYou | BotStatus::Working { .. } | BotStatus::Ready);
        let next = bot.filter(|_| runs).and_then(|bot| next_routine(app, bot, &at));
        let next = next.map(|words| {
            let clock = icon(Icon::Clock, 12.0).color(c.text_faint);
            row()
                .w_full()
                .gap(6.0)
                .items_center()
                .child(clock)
                .child(small(words, c.text_faint).truncate().shrink())
        });
        col().w(226.0).gap(8.0).child(head).children(about).children(next)
    }
}

/// The routine that runs next, and when.
fn next_routine(app: &App, bot: &Bot, at: &BotRef) -> Option<String> {
    let tasks = bots(app).machines.get(&at.environment)?.tasks.as_ref()?;
    let (task, at) = details::routines::next(tasks, &bot.thread_id)?;
    Some(format!("{} · {}", task.title, tr(app).upcoming(at, now_ms())))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use t3_store::fixtures::{self, patch};

    use super::*;

    const CHAT: &str = "plan";

    fn start(name: &str) -> (App, ThreadRef) {
        let mut app = App::default();
        let folder = format!("bot-tab-{name}-{}", std::process::id());
        t3_store::register(&mut app);
        t3_prefs::register_in(&mut app, &std::env::temp_dir().join(folder));
        fixtures::fill(&mut app);
        app.insert(Bots::default());
        list(&mut app, json!([{ "id": "b", "name": "Pixel", "pet": "cat", "threadId": CHAT }]));
        (app, ThreadRef { environment: fixtures::ENVIRONMENT.into(), thread: CHAT.into() })
    }

    fn list(app: &mut App, listed: Value) {
        let environment: EnvironmentId = fixtures::ENVIRONMENT.into();
        let listed = serde_json::from_value(listed).unwrap();
        let machines = &mut state(app).machines;
        machines.entry(environment.clone()).or_default().bots = Some(listed);
        remember(app, &environment);
    }

    #[test]
    fn a_tab_knows_its_bot_while_the_server_is_away_and_after_a_restart() {
        let (mut app, chat) = start("known");
        assert_eq!(of(&app, &chat).unwrap().name, "Pixel");
        state(&mut app).machines.clear();
        assert_eq!(of(&app, &chat).unwrap().sign(&app), Some(Sign::Thread));
        assert_eq!(load(&app), bots(&app).known);
        // Another chat after it was cleared, then no bot at all.
        list(&mut app, json!([{ "id": "b", "name": "Pixel", "pet": "cat", "threadId": "new" }]));
        assert_eq!(of(&app, &chat), None);
        list(&mut app, json!([]));
        assert!(load(&app).is_empty());
    }

    #[test]
    fn the_sign_is_the_most_pressing_thing() {
        let (mut app, chat) = start("sign");
        let mut look = |thread: Value, more: Value| {
            patch(&mut app, &mut Tx::default(), CHAT, thread);
            let mut bot = json!({ "id": "b", "name": "Pixel", "pet": "cat", "threadId": CHAT });
            bot.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            list(&mut app, json!([bot]));
            match of(&app, &chat).unwrap().sign(&app) {
                Some(Sign::News { words, count, .. }) => (words, count),
                Some(Sign::Thread) => ("as a thread".into(), 0),
                None => ("".into(), 0),
            }
        };
        let now = t3_store::Timestamp::now();
        let unread = json!({ "status": "completed", "latestRunId": "r",
            "latestRunCompletedAt": now, "lastVisitedAt": now.plus(-1000), "updatedAt": now });
        assert_eq!(look(unread.clone(), json!({})), ("1 new".into(), 1));
        assert_eq!(look(unread, json!({ "pendingOks": 1 })), ("Needs you".into(), 0));
        let failed = json!({ "status": "failed", "lastVisitedAt": now.plus(-1000) });
        assert_eq!(look(failed, json!({})), ("Failed".into(), 0));
        assert_eq!(look(json!({ "status": "failed", "lastVisitedAt": now }), json!({})).1, 0);
        let running = json!({ "status": "running", "latestRunCompletedAt": null });
        assert_eq!(look(running, json!({})), ("as a thread".into(), 0));
    }

    #[test]
    fn a_pet_moves_once_for_news_and_not_for_what_was_there() {
        let (mut app, _) = start("stir");
        let mut tx = Tx::default();
        let now = t3_store::Timestamp::now();
        let visited = |at| {
            json!({ "status": "completed", "latestRunId": "r",
            "latestRunCompletedAt": now, "lastVisitedAt": at, "updatedAt": now })
        };
        patch(&mut app, &mut tx, CHAT, visited(now.plus(-1000)));
        stir(&mut app, &mut tx);
        assert_eq!(pets::playing(&app), None);
        patch(&mut app, &mut tx, CHAT, visited(now));
        stir(&mut app, &mut tx);
        assert_eq!(pets::playing(&app), None);
        patch(&mut app, &mut tx, CHAT, visited(now.plus(-1000)));
        stir(&mut app, &mut tx);
        assert_eq!(pets::playing(&app), Some("happy"));
    }
}
