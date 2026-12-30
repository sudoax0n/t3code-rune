//! The user's bots in a thread that is not theirs: what the user asked them there, what they
//! answered, and which ones watch it.

use std::collections::HashMap;
use std::sync::Arc;

use rune::{Cx, El, col, row, text};
use serde::Deserialize;
use serde_json::json;
use t3_core::{App, StreamEvent, Subscription, ThreadRef, intent};
use t3_prefs::{Arg, t};
use t3_settings_connections::bots as access;
use t3_store::{Id, Store, Timestamp};
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, font};

use crate::data::{self, BotRef, bots};
use crate::model::read_list;
use crate::{pets, rules};

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Guest {
    name: String,
    pet: String,
    /// The machine it lives on. None for a bot on the thread's own.
    machine: Option<String>,
}

/// A tag by the user or a bot's answer to one. The thread's agent reads neither.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: Id,
    bot: Guest,
    author: Id,
    pub text: String,
    /// Of a tag: waiting, answered or failed.
    status: Option<Id>,
    pub created_at: Timestamp,
}

impl Note {
    pub fn by_user(&self) -> bool {
        &*self.author == "user"
    }

    fn waits(&self) -> bool {
        self.by_user() && self.status.as_deref() == Some("waiting")
    }
}

/// A bot on a linked machine, for which the thread's server watches.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Watcher {
    id: Id,
    bot: Guest,
    goal: Option<String>,
}

#[derive(Default)]
struct Visited {
    notes: Arc<[Note]>,
    watchers: Vec<Watcher>,
    stream: Option<Subscription>,
}

/// The threads that are open, by what bots do in them.
#[derive(Default)]
pub struct Guests(HashMap<ThreadRef, Visited>);

/// A bot was asked or answered in this thread.
pub struct NotesChanged(pub ThreadRef);

pub fn register(app: &mut App) {
    app.insert(Guests::default());
    app.on::<t3_store::DetailChanged>(|app, _, changed| {
        if !app.get::<Guests>().0.contains_key(&changed.0) {
            follow(app, &changed.0);
        }
    });
    app.on::<intent::Navigate>(|app, _, _| leave_closed(app));
    access::on_change(app, |app, tx, environment| {
        let open = app.get::<Guests>().0.keys();
        let open: Vec<_> = open.filter(|it| it.environment == *environment).cloned().collect();
        for thread in open {
            if access::enabled(app, environment) {
                follow(app, &thread);
            } else if let Some(visited) = app.get_mut::<Guests>().0.get_mut(&thread) {
                let had_notes = !visited.notes.is_empty();
                *visited = Visited::default();
                if had_notes {
                    app.emit(tx, NotesChanged(thread));
                }
            }
        }
    });
}

fn leave_closed(app: &mut App) {
    let store = app.get::<Store>();
    let open = app.get::<Guests>().0.keys();
    let closed: Vec<_> = open.filter(|it| store.detail(it).is_none()).cloned().collect();
    let guests = app.get_mut::<Guests>();
    closed.iter().for_each(|thread| drop(guests.0.remove(thread)));
}

fn follow(app: &mut App, thread: &ThreadRef) {
    leave_closed(app);
    if app.get::<Store>().detail(thread).is_none() {
        return;
    }
    // Remember open threads while the config or session is still on its way.
    let visited = app.get_mut::<Guests>().0.entry(thread.clone()).or_default();
    if visited.stream.is_some() || !access::enabled(app, &thread.environment) {
        return;
    }
    let payload = json!({ "threadId": thread.thread });
    let at = thread.clone();
    let method = "bots.subscribeThreadNotes";
    let stream = app.subscribe(&thread.environment, method, payload, move |app, tx, event| {
        let StreamEvent::Values(values) = event else { return };
        // Each one replaces the last.
        let Some(mut value) = values.into_iter().next_back() else { return };
        let Some(visited) = app.get_mut::<Guests>().0.get_mut(&at) else { return };
        if visited.stream.is_none() {
            return;
        }
        visited.watchers = read_list(&mut value, "watchers");
        let notes: Vec<Note> = read_list(&mut value, "notes");
        if *visited.notes != *notes {
            visited.notes = notes.into();
            app.emit(tx, NotesChanged(at.clone()));
        }
        tx.animated();
    });
    app.get_mut::<Guests>().0.entry(thread.clone()).or_default().stream = stream;
}

/// What the user asked bots in this thread and what they answered, oldest first.
pub fn notes(app: &App, thread: &ThreadRef) -> Arc<[Note]> {
    let visited = app.try_get::<Guests>().and_then(|guests| guests.0.get(thread));
    visited.map(|it| it.notes.clone()).unwrap_or_default()
}

/// A pet that cannot be loaded from here, such as one drawn on another machine, is a cat.
fn pet(app: &App, thread: &ThreadRef, bot: &Guest, size: f32) -> El {
    let home = if bot.machine.is_none() { &*thread.environment } else { "" };
    let known = pets::is_built_in(&bot.pet) || !pets::label(app, home, &bot.pet).is_empty();
    pets::avatar(app, home, if known { &bot.pet } else { "cat" }, "idle", size)
}

/// One note in the conversation. A bot's stands apart from what the agent says.
pub fn note_row(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, note: &Note) -> El {
    let c = &app.colors;
    let name = || [("name", Arg::from(&*note.bot.name))];
    let bubble = || col().max_w_frac(0.85).shrink().min_w(0.0).radius(16.0).px(14.0).py(10.0);
    if note.by_user() {
        let words = text(&note.text).font(font::BODY).color(c.text).wrap().selectable(true);
        let state = if note.waits() { "For {name} · waiting for an answer" } else { "For {name}" };
        let state = text(t(app, state, &name())).font(font::SMALL).color(c.text_muted);
        return col()
            .w_full()
            .items_end()
            .gap(4.0)
            .role("article")
            .label(t(app, "You, to {name}", &name()))
            .child(bubble().fill(c.message).child(words))
            .child(
                row().gap(4.0).items_center().child(pet(app, thread, &note.bot, 14.0)).child(state),
            );
    }
    let place = match &note.bot.machine {
        Some(machine) => format!("{} · {machine}", note.bot.name),
        None => note.bot.name.clone(),
    };
    let place = t(app, "{where} · not sent to the agent", &[("where", place.into())]);
    let key = format!("bot-note-{}", note.id);
    let words = t3_markdown::markdown(app, cx, &key, &note.text, false, Some(thread));
    let said = bubble()
        .fill(c.text.alpha(0.03))
        .border(1.0, c.border)
        .gap(4.0)
        .child(text(place).font(font::SMALL_MEDIUM).color(c.text_muted).truncate())
        .child(words);
    row()
        .w_full()
        .gap(8.0)
        .items_start()
        .role("article")
        .label(note.bot.name.clone())
        .child(pet(app, thread, &note.bot, 24.0))
        .child(said)
}

/// How a bot is sent away.
#[derive(Clone)]
enum Leave {
    Own(BotRef),
    Watcher(Id),
}

/// A line for each bot in the thread: watching it, or answering a tag.
pub fn here(app: &App, thread: &ThreadRef) -> Vec<El> {
    let Some(guests) = app.try_get::<Guests>() else { return Vec::new() };
    if !access::enabled(app, &thread.environment) {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut named: Vec<(String, Option<String>)> = Vec::new();
    for (at, bot) in data::all(app) {
        let Some(session) = rules::session_of(&at, bot, thread).filter(|it| it.watching) else {
            continue;
        };
        let away = at.environment != thread.environment;
        let machine = session.machine.clone().filter(|_| away);
        let mark = pets::avatar(app, &at.environment, &bot.pet, "idle", 18.0);
        let (goal, leave) = (session.goal.as_deref(), Leave::Own(at.clone()));
        lines.push(line(app, thread, mark, &bot.name, machine.as_deref(), goal, Some(leave)));
        named.push((bot.name.clone(), machine));
    }
    let visited = guests.0.get(thread);
    for it in visited.into_iter().flat_map(|visited| &visited.watchers) {
        let mark = pet(app, thread, &it.bot, 18.0);
        let (machine, goal) = (it.bot.machine.as_deref(), it.goal.as_deref());
        let leave = Leave::Watcher(it.id.clone());
        lines.push(line(app, thread, mark, &it.bot.name, machine, goal, Some(leave)));
        named.push((it.bot.name.clone(), it.bot.machine.clone()));
    }
    for note in notes(app, thread).iter().filter(|note| note.waits()) {
        let who = (note.bot.name.clone(), note.bot.machine.clone());
        if !named.contains(&who) {
            let mark = pet(app, thread, &note.bot, 18.0);
            lines.push(line(app, thread, mark, &who.0, who.1.as_deref(), None, None));
            named.push(who);
        }
    }
    lines
}

fn line(
    app: &App,
    thread: &ThreadRef,
    mark: El,
    name: &str,
    machine: Option<&str>,
    goal: Option<&str>,
    leave: Option<Leave>,
) -> El {
    let c = &app.colors;
    let args = [("name", Arg::from(name))];
    let doing = if leave.is_some() { "{name} is watching" } else { "{name} is answering" };
    let detail = [machine, goal].into_iter().flatten().filter(|part| !part.is_empty());
    let detail = detail.collect::<Vec<_>>().join(" · ");
    let detail =
        (!detail.is_empty()).then(|| text(detail).font(font::TINY).color(c.text_muted).truncate());
    let words = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(text(t(app, doing, &args)).font(font::ROW_MEDIUM).color(c.text_prose).truncate())
        .children(detail);
    let stop = leave.map(|leave| {
        let to = thread.clone();
        Button::icon(Icon::X, t(app, "Stop {name} watching", &args))
            .key("stop-watching")
            .kind(ButtonKind::GhostMuted)
            .size(ButtonSize::Xs)
            .disabled(bots(app).unwatching.contains(thread))
            .on_press(move |app, _| stop(app, &to, &leave))
            .build(app)
    });
    row()
        .key(format!("bot-here-{name}-{}", machine.unwrap_or_default()))
        .w_full()
        .min_h(32.0)
        .px(10.0)
        .py(4.0)
        .gap(8.0)
        .items_center()
        .child(mark)
        .child(words)
        .children(stop)
}

fn stop(app: &mut App, thread: &ThreadRef, leave: &Leave) {
    let watcher = match leave {
        Leave::Own(at) => return crate::started_by::stop(app, at, thread),
        Leave::Watcher(id) => id,
    };
    if !data::state(app).unwatching.insert(thread.clone()) {
        return;
    }
    let payload = json!({ "threadId": thread.thread, "watcherId": watcher });
    let (method, failed) = ("bots.stopThreadWatcher", "Could not stop watching");
    let to = thread.clone();
    data::ask(app, &thread.environment, method, payload, failed, move |app, _, _| {
        data::state(app).unwatching.remove(&to);
    });
}
