//! Reading replies aloud, through the voice chosen in Voice settings.
//!
//! ```ignore
//! row().children(read_aloud::button(app, &thread, &item, markdown))  // under a reply
//! col().children(read_aloud::bar(app, &thread))                      // above the composer
//! ```

mod passage;
mod player;
mod position;
mod spoken;
pub(crate) mod system;
pub use position::Position;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{El, Live, Tx, el, row, text};
use serde_json::json;
use t3_core::{App, ThreadRef, intent::RevealItem};
use t3_prefs::client::{self, ReadAloudProvider};
use t3_prefs::t;
use t3_ui::{Button, ButtonKind, ButtonSize, FieldSize, Icon, Select, Toast, font, toast};

use crate::http::{self, Body, Endpoint, LONG};
pub use passage::Passage;
use player::Control;
pub use player::Status;

pub const SPEEDS: [f64; 4] = [0.75, 1.0, 1.25, 1.5];
/// How tall each bar of the waveform stands at full loudness, against the tallest.
const BARS: [f32; 5] = [0.5, 0.8, 1.0, 0.8, 0.5];

/// Ask the visible timeline to keep this reply's spoken word in view.
#[derive(Clone)]
pub struct Follow {
    pub thread: ThreadRef,
    pub item: Arc<str>,
}

pub(crate) enum Start {
    Byte(usize),
    Selection(Passage),
}

struct Reading {
    // The preview in settings has no thread or timeline item.
    target: Option<Follow>,
    position: Option<Position>,
    words: Vec<Range<usize>>,
    follow: bool,
    status: Status,
    waveform: Waveform,
    /// Dropping it stops the reading.
    controls: player::Controls,
}

#[derive(Default)]
struct Reader {
    reading: Option<Reading>,
    /// Late events from an earlier reading are dropped.
    turn: u64,
    warmed: HashMap<(String, String), Instant>,
}

pub(crate) fn register(app: &mut App) {
    app.insert(Reader::default());
}

/// Whether a voice is set up, so replies can offer a button.
pub fn enabled(app: &App) -> bool {
    let settings = &client::settings(app).read_aloud;
    match settings.provider {
        ReadAloudProvider::Off => false,
        ReadAloudProvider::System => system::available(),
        _ => settings.environment_id.is_some(),
    }
}

fn reading(app: &App) -> Option<&Reading> {
    app.try_get::<Reader>()?.reading.as_ref()
}

pub(crate) fn preview_status(app: &App) -> Option<Status> {
    reading(app).filter(|reading| reading.target.is_none()).map(|reading| reading.status)
}

fn reads_thread(app: &App, thread: &ThreadRef) -> bool {
    reading(app)
        .and_then(|reading| reading.target.as_ref())
        .is_some_and(|target| &target.thread == thread)
}

fn for_item<'a>(app: &'a App, thread: &ThreadRef, item: &str) -> Option<&'a Reading> {
    reading(app).filter(|reading| {
        reading
            .target
            .as_ref()
            .is_some_and(|target| &target.thread == thread && &*target.item == item)
    })
}

pub fn position<'a>(app: &'a App, thread: &ThreadRef, item: &str) -> Option<&'a Position> {
    for_item(app, thread, item)?.position.as_ref()
}

/// Reuse the worker's source map when the listener clicks a word.
pub fn word_ranges(app: &App, thread: &ThreadRef, item: &str) -> Vec<Range<usize>> {
    for_item(app, thread, item).map(|reading| reading.words.clone()).unwrap_or_default()
}

pub fn seek(
    app: &mut App,
    tx: &mut Tx,
    thread: &ThreadRef,
    item: &str,
    markdown: &str,
    from: usize,
) {
    if for_item(app, thread, item).is_some() {
        read_from(
            app,
            tx,
            Some(Follow { thread: thread.clone(), item: item.into() }),
            markdown,
            Start::Byte(from),
        );
    }
}

/// Leave the viewport alone once the listener scrolls away.
pub fn watch_scroll(app: &App, thread: &ThreadRef, viewport: El) -> El {
    if !reads_thread(app, thread) || !reading(app).is_some_and(|reading| reading.follow) {
        return viewport;
    }
    let thread = thread.clone();
    viewport.on_wheel(move |app: &mut App, _: rune::WheelEvent, _: &mut Tx| {
        if reads_thread(app, &thread)
            && let Some(reading) = &mut app.get_mut::<Reader>().reading
        {
            reading.follow = false;
        }
        false
    })
}

fn jump(app: &mut App, tx: &mut Tx) {
    let Some(reading) = &mut app.get_mut::<Reader>().reading else { return };
    let Some(Follow { thread, item }) = reading.target.clone() else { return };
    reading.follow = true;
    app.emit(tx, RevealItem { thread, item });
}

/// Stops when the thread being read leaves the screen.
pub fn leave_thread(app: &mut App, thread: &ThreadRef) {
    if reads_thread(app, thread) {
        stop(app);
    }
}

/// Starts at the selected words, falling back to the beginning when the selection is gone.
pub fn read_from_here(
    app: &mut App,
    tx: &mut Tx,
    thread: &ThreadRef,
    item: &str,
    markdown: &str,
    passage: &Passage,
) {
    read_from(
        app,
        tx,
        Some(Follow { thread: thread.clone(), item: item.into() }),
        markdown,
        Start::Selection(passage.clone()),
    );
}

/// Speech that belongs to no thread, such as a pet's. `owner` names it.
fn loose(owner: &str) -> Follow {
    let thread = ThreadRef { environment: owner.into(), thread: owner.into() };
    Follow { thread, item: owner.into() }
}

pub fn say(app: &mut App, tx: &mut Tx, owner: &str, text: &str) {
    read_from(app, tx, Some(loose(owner)), text, Start::Byte(0));
}

pub fn is_saying(app: &App, owner: &str) -> bool {
    for_item(app, &loose(owner).thread, owner).is_some()
}

pub(crate) fn read_from(
    app: &mut App,
    tx: &mut Tx,
    target: Option<Follow>,
    markdown: &str,
    from: Start,
) {
    stop(app);
    let settings = client::settings(app).read_aloud.clone();
    let Some(handle) = app.handle.clone() else { return };
    let endpoint = if settings.provider == ReadAloudProvider::System {
        None
    } else {
        let Some(endpoint) = settings.environment_id.as_ref().and_then(|id| Endpoint::of(app, id))
        else {
            return failed(
                app,
                tx,
                "Connect to the read-aloud environment selected in Settings → Voice.",
            );
        };
        Some(endpoint)
    };
    let reader = app.get_mut::<Reader>();
    reader.turn += 1;
    let turn = reader.turn;
    let waveform = Waveform::default();
    let bars = waveform.clone();
    let show = move |level| bars.show(level);
    let controls =
        player::read(endpoint, settings, markdown.to_owned(), from, show, move |event| {
            handle.update(move |app: &mut App, tx: &mut Tx| heard(app, tx, turn, event));
        });
    app.get_mut::<Reader>().reading = Some(Reading {
        target,
        position: None,
        words: Vec::new(),
        follow: true,
        status: Status::Loading,
        waveform,
        controls,
    });
}

fn heard(app: &mut App, tx: &mut Tx, turn: u64, event: player::Event) {
    let reader = app.get_mut::<Reader>();
    if reader.turn != turn {
        return;
    }
    let Some(reading) = &mut reader.reading else {
        return;
    };
    match event {
        player::Event::Status(status) => reading.status = status,
        player::Event::Words(words) => reading.words = words,
        player::Event::Position(position) => {
            reading.position = Some(position);
            if reading.follow
                && let Some(target) = reading.target.clone()
            {
                app.emit(tx, target);
            }
        }
        player::Event::Done => reader.reading = None,
        player::Event::Failed(why) => {
            reader.reading = None;
            failed(app, tx, &why);
        }
    }
}

fn failed(app: &mut App, tx: &mut Tx, why: &str) {
    let (title, why) = (t(app, "Could not read aloud", &[]), t(app, why, &[]));
    toast(app, tx, Toast::error(title).description(why));
}

fn control(app: &App, control: Control) {
    if let Some(reading) = reading(app) {
        _ = reading.controls.sender.send(control);
    }
}

pub fn pause(app: &App) {
    control(app, Control::Pause);
}

pub fn resume(app: &App) {
    control(app, Control::Resume);
}

pub fn stop(app: &mut App) {
    app.get_mut::<Reader>().reading = None;
}

/// Loads a local voice ahead of time, for example when a reply's button is hovered.
pub fn warm(app: &mut App) {
    let settings = &client::settings(app).read_aloud;
    let Some(environment) = settings.environment_id.clone() else {
        return;
    };
    if settings.provider != ReadAloudProvider::Local {
        return;
    }
    let model = settings.model.clone();
    let key = (environment.clone(), model.clone());
    let warmed = &mut app.get_mut::<Reader>().warmed;
    if warmed.get(&key).is_some_and(|at| at.elapsed() < Duration::from_secs(4 * 60)) {
        return;
    }
    warmed.insert(key.clone(), Instant::now());
    let body = Body::Json(json!({ "model": model }));
    let path = "/api/voice/synthesis/local/prepare";
    http::call(app, &environment, "POST", path, body, LONG, move |app, _, result| {
        if result.is_err() {
            app.get_mut::<Reader>().warmed.remove(&key);
        }
    });
}

/// The button under a reply. `None` while reading aloud is off. The player above the composer shows
/// what is being read; this only marks which reply.
pub fn button(
    app: &App,
    thread: &ThreadRef,
    item: &str,
    markdown: impl Fn(&App) -> String + 'static,
) -> Option<El> {
    if !enabled(app) {
        return None;
    }
    let status = for_item(app, thread, item).map(|reading| reading.status);
    let target = Follow { thread: thread.clone(), item: item.into() };
    let label = match status {
        None => "Read aloud",
        Some(Status::Loading | Status::Playing) => "Stop reading",
        Some(Status::Paused) => "Resume reading",
    };
    let tip = if status == Some(Status::Loading) { "Cancel speech generation" } else { label };
    let button = Button::icon(Icon::Volume2, t(app, label, &[]))
        .key(format!("read-aloud:{item}"))
        .kind(if status.is_some() { ButtonKind::Ghost } else { ButtonKind::GhostMuted })
        .size(ButtonSize::Xs)
        .pressed(status.is_some())
        .tooltip(t(app, tip, &[]))
        .on_press(move |app: &mut App, tx: &mut Tx| {
            match for_item(app, &target.thread, &target.item).map(|reading| reading.status) {
                None => read_from(app, tx, Some(target.clone()), &markdown(app), Start::Byte(0)),
                Some(Status::Paused) => resume(app),
                Some(Status::Loading | Status::Playing) => stop(app),
            }
        });
    Some(button.build(app).on_hover(warm))
}

/// What is being read in this thread, how loud and how fast. `None` when nothing is.
pub fn bar(app: &App, thread: &ThreadRef) -> Option<El> {
    let reading = reading(app).filter(|_| reads_thread(app, thread))?;
    let c = &app.colors;
    let paused = reading.status == Status::Paused;
    let small = |icon, label: &str, key: &str| {
        let label = t(app, label, &[]);
        Button::icon(icon, label.clone()).key(key).ghost().size(ButtonSize::Xs).tooltip(label)
    };
    let toggle = if paused {
        small(Icon::Play, "Resume reading", "read-aloud-resume")
            .on_press(|app: &mut App, _: &mut Tx| resume(app))
    } else {
        small(Icon::Pause, "Pause reading", "read-aloud-pause")
            .on_press(|app: &mut App, _: &mut Tx| pause(app))
    };
    let state = match reading.status {
        Status::Loading => "Preparing to read",
        Status::Paused => "Paused",
        Status::Playing => "Reading aloud",
    };
    let speed = client::settings(app).read_aloud.speed;
    let times = |speed: f64| format!("{speed}×");
    let mut speeds = Select::new("read-aloud-speed", t(app, "Read-aloud speed", &[]))
        .size(FieldSize::Compact)
        .width(72.0)
        .inline();
    for option in SPEEDS {
        speeds = speeds.option(option.to_string(), times(option));
    }
    let speeds =
        speeds.current(speed.to_string()).placeholder(times(speed)).on_change(|app, id, tx| {
            if let Ok(speed) = id.parse::<f64>() {
                client::update(app, tx, |settings| settings.read_aloud.speed = speed);
                control(app, Control::Speed(speed as f32));
            }
        });
    Some(
        row()
            .key("read-aloud-bar")
            .w_full()
            .h(36.0)
            .px(8.0)
            .gap(8.0)
            .items_center()
            .role("toolbar")
            .label(t(app, "Read aloud", &[]))
            .child(toggle.build(app))
            .children(reading.follow.then(|| {
                text(t(app, state, &[])).font(font::SMALL).color(c.text_muted).shrink().truncate()
            }))
            .children((!reading.follow).then(|| {
                Button::new(t(app, "Jump to current", &[]))
                    .key("read-aloud-current")
                    .size(ButtonSize::Xs)
                    .on_press(jump)
                    .build(app)
            }))
            .child(el().grow(1.0))
            .child(reading.waveform.view(app))
            .child(speeds.build(app))
            .child(
                small(Icon::Square, "Stop reading", "read-aloud-stop")
                    .on_press(|app: &mut App, _: &mut Tx| stop(app))
                    .build(app),
            ),
    )
}

/// Bars that stand taller in the middle, all following one loudness. The player moves them itself,
/// so the window is not drawn again for every sound.
#[derive(Clone)]
struct Waveform([Live<f32>; BARS.len()]);

impl Default for Waveform {
    fn default() -> Self {
        Self(BARS.map(|_| Live::new(Self::height(0.0))))
    }
}

impl Waveform {
    fn height(level: f32) -> f32 {
        14.0 * (0.2 + 0.8 * level)
    }

    fn show(&self, level: f32) {
        for (bar, most) in self.0.iter().zip(BARS) {
            bar.set(Self::height(level * most));
        }
    }

    fn view(&self, app: &App) -> El {
        let bar = |height| el().w(2.0).live_height(height).radius(1.0).fill(app.colors.text_muted);
        row().h(16.0).gap(2.0).items_center().children(self.0.iter().map(bar))
    }
}
