//! The thread that makes speech a piece at a time and plays it.

use std::io::Cursor;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use serde_json::{Value, json};
use t3_prefs::client::ReadAloud;

use super::position::{Piece, Position};
use crate::http::{Body, Endpoint, LONG, SHORT, encode};

pub enum Control {
    Pause,
    Resume,
    Speed(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Loading,
    Playing,
    Paused,
}

pub enum Event {
    Words(Vec<std::ops::Range<usize>>),
    Status(Status),
    Position(Position),
    Done,
    Failed(String),
}

pub struct Controls {
    pub sender: Sender<Control>,
    stopped: Arc<AtomicBool>,
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

/// Prepare the text and play it off the UI thread. Dropping the controls also
/// stops synthesis, even while the player is waiting for the first clip.
pub fn read(
    endpoint: Option<Endpoint>,
    settings: ReadAloud,
    markdown: String,
    start: super::Start,
    show: impl Fn(f32) + Send + 'static,
    on: impl Fn(Event) + Send + 'static,
) -> Controls {
    let (sender, heard) = channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let controls = Controls { sender, stopped: stopped.clone() };
    std::thread::spawn(move || {
        let from = match start {
            super::Start::Byte(at) => at,
            super::Start::Selection(passage) => passage.find(&markdown).unwrap_or(0),
        };
        let (pieces, words) = super::position::plan(&markdown, settings.skip_code_blocks, from);
        drop(markdown);
        if stopped.load(Ordering::Relaxed) {
            return;
        }
        if pieces.is_empty() {
            return on(Event::Failed("There is no text to read.".into()));
        }
        on(Event::Words(words));
        match run(endpoint, &settings, pieces, &heard, stopped, &show, &on) {
            Ok(true) => on(Event::Done),
            Ok(false) => {}
            Err(why) => on(Event::Failed(why)),
        }
    });
    controls
}

struct Sound {
    source: rodio::buffer::SamplesBuffer,
    /// Loudness every [`TICK`].
    levels: Vec<f32>,
}

const TICK: Duration = Duration::from_millis(50);

/// `false` when the listener went away first.
fn run(
    endpoint: Option<Endpoint>,
    settings: &ReadAloud,
    pieces: Vec<Piece>,
    controls: &Receiver<Control>,
    stopped: Arc<AtomicBool>,
    show: &dyn Fn(f32),
    on: &dyn Fn(Event),
) -> Result<bool, String> {
    on(Event::Status(Status::Loading));
    let provider = settings.provider.as_str();
    let catalog = if let Some(endpoint) = &endpoint {
        let catalog = endpoint
            .json("GET", &format!("/api/voice/synthesis/{provider}/models"), Body::Empty, SHORT)
            .map_err(|why| why.message)?;
        if let Some(why) = catalog["error"].as_str() {
            return Err(why.to_owned());
        }
        catalog
    } else {
        Value::Null
    };
    let model = Some(settings.model.as_str()).filter(|model| !model.is_empty());
    let model = model.or(catalog["defaultModel"].as_str()).unwrap_or_default().to_owned();
    // Sound a provider already sped up plays as it is.
    let made_at = if applies_speed(&catalog, &model) { settings.speed as f32 } else { 1.0 };

    // One piece is made ahead while the one before it plays.
    let (made, sounds) = std::sync::mpsc::sync_channel(1);
    let maker = (endpoint, settings.clone(), stopped.clone());
    std::thread::spawn(move || {
        let (endpoint, settings, stopped) = maker;
        for piece in pieces {
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let sound = match &endpoint {
                Some(endpoint) => make(endpoint, &settings, &model, &piece.text, &stopped),
                None => super::system::synthesize(&settings.voice, &piece.text, &stopped).and_then(
                    |wav| {
                        decode_wav(&wav)
                            .ok_or_else(|| "Could not play the system voice.".to_owned())
                    },
                ),
            };
            let failed = sound.is_err();
            if made.send((sound, piece)).is_err() || failed {
                return;
            }
        }
    });

    if stopped.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let mut output: MixerDeviceSink = DeviceSinkBuilder::open_default_sink()
        .map_err(|_| "Could not play the generated speech.".to_owned())?;
    // Stopping early is what Stop does, not worth a line in the log.
    output.log_on_drop(false);
    let player = Player::connect_new(output.mixer());
    player.set_speed(settings.speed as f32 / made_at);
    let mut paused = false;
    // Applies a control, or reports that the reader has gone.
    let obey = |paused: &mut bool, wait: Duration| match controls.recv_timeout(wait) {
        Ok(Control::Pause) => {
            *paused = true;
            player.pause();
            show(0.0);
            on(Event::Status(Status::Paused));
            true
        }
        Ok(Control::Resume) => {
            *paused = false;
            player.play();
            let status = if player.empty() { Status::Loading } else { Status::Playing };
            on(Event::Status(status));
            true
        }
        Ok(Control::Speed(speed)) => {
            player.set_speed(speed / made_at);
            true
        }
        Err(RecvTimeoutError::Timeout) => true,
        Err(RecvTimeoutError::Disconnected) => false,
    };
    loop {
        let (sound, piece) = loop {
            match sounds.try_recv() {
                Ok((sound, piece)) => break (sound?, piece),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(true),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if !obey(&mut paused, TICK) {
                        return Ok(false);
                    }
                }
            }
        };
        if stopped.load(Ordering::Relaxed) {
            return Ok(false);
        }
        player.append(sound.source);
        if !paused {
            on(Event::Status(Status::Playing));
        }
        let mut level = 0.0;
        let mut previous = Duration::ZERO;
        let mut elapsed = 0.0;
        let mut last = None;
        while !player.empty() {
            // Paused, nothing changes until a control arrives, so nothing needs to wake.
            let wait = if paused { Duration::from_secs(3_600) } else { TICK };
            let speed = player.speed();
            if !obey(&mut paused, wait) {
                return Ok(false);
            }
            if !paused {
                let position = player.get_pos();
                elapsed += position.saturating_sub(previous).as_secs_f32() * speed;
                previous = position;
                let at = elapsed / TICK.as_secs_f32();
                let byte = (at / sound.levels.len() as f32 * piece.text.len() as f32) as usize;
                let index = piece
                    .words
                    .partition_point(|(end, _)| *end <= byte)
                    .min(piece.words.len().saturating_sub(1));
                if last != Some(index)
                    && let Some((_, word)) = piece.words.get(index)
                {
                    last = Some(index);
                    on(Event::Position(word.clone()));
                }
                let target = sound.levels.get(at as usize).copied().unwrap_or(0.0);
                level += (target - level) * if target > level { 0.5 } else { 0.25 };
                show(level);
            }
        }
        show(0.0);
        if !paused {
            on(Event::Status(Status::Loading));
        }
    }
}

fn applies_speed(catalog: &Value, model: &str) -> bool {
    let models = catalog["models"].as_array();
    let own = models.and_then(|models| models.iter().find(|entry| entry["id"] == model));
    own.and_then(|entry| entry["speedAppliedByProvider"].as_bool())
        .or(catalog["speedAppliedByProvider"].as_bool())
        .unwrap_or(false)
}

fn make(
    endpoint: &Endpoint,
    settings: &ReadAloud,
    model: &str,
    text: &str,
    stopped: &AtomicBool,
) -> Result<Sound, String> {
    let provider = settings.provider.as_str();
    let request = json!({
        "text": text,
        "model": model,
        "voice": settings.voice,
        "speed": settings.speed,
        "language": settings.language,
    });
    let path = format!("/api/voice/synthesis/{provider}/stream");
    let started =
        endpoint.json("POST", &path, Body::Json(request), LONG).map_err(|why| why.message)?;
    // An in-flight HTTP call can finish after Stop. Do not start a second one.
    if stopped.load(Ordering::Relaxed) {
        return Err("Reading stopped.".into());
    }
    let token = encode(started["token"].as_str().unwrap_or_default());
    let file = endpoint
        .bytes(&format!("/api/voice/synthesis/audio?token={token}"), LONG)
        .map_err(|why| why.message)?;
    decode(file).ok_or_else(|| "Could not play the generated speech.".into())
}

fn decode(file: Vec<u8>) -> Option<Sound> {
    let decoder = Decoder::new(Cursor::new(file)).ok()?;
    let (channels, rate) = (decoder.channels(), decoder.sample_rate());
    from_samples(channels, rate, decoder.collect())
}

fn decode_wav(file: &[u8]) -> Option<Sound> {
    let clip = rune_media_av::AudioClip::from_wav_bytes(file).ok()?;
    from_samples(
        clip.channels().try_into().ok()?,
        clip.sample_rate().try_into().ok()?,
        clip.samples().to_vec(),
    )
}

fn from_samples(
    channels: std::num::NonZeroU16,
    rate: std::num::NonZeroU32,
    samples: Vec<f32>,
) -> Option<Sound> {
    if samples.is_empty() {
        return None;
    }
    let tick = (rate.get() as usize * usize::from(channels.get()) / 20).max(1);
    let loudness = |samples: &[f32]| {
        let energy: f32 = samples.iter().map(|sample| sample * sample).sum();
        ((energy / samples.len() as f32).sqrt() * 4.0).min(1.0)
    };
    let levels = samples.chunks(tick).map(loudness).collect();
    Some(Sound { source: rodio::buffer::SamplesBuffer::new(channels, rate, samples), levels })
}
