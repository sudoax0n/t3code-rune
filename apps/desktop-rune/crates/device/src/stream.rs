//! One device's live picture and its input, on worker threads.
//!
//! Simulators send video over HTTP and take input on a separate socket. Emulators use one socket
//! for both. WebRTC-only devices keep a separate input socket. A decoder thread owns the picture
//! and the wait for its first frame.

mod webrtc;

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polling::{Event as Readiness, Events, Poller};
use rune::Pixels;
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{HandshakeError, Message, WebSocket};

use crate::decode::FrameDecoder;
use crate::net::{self, Halt, Hub, RETRY_DELAY, lock};
use crate::protocol::{self, AvcConfig, Input, Orientation, Screen, SimChunk, Wire};
use crate::record::Recorder;

const FIRST_FRAME: Duration = Duration::from_secs(15);
/// More frames than this waiting means decoding cannot keep up.
const LATE_FRAMES: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connecting(Option<String>),
    Streaming,
    Failed(String),
    /// The server refused this session's token.
    Unauthorized,
    Screen(Screen),
    Input {
        connected: bool,
        detail: Option<String>,
    },
    /// A recording ended, by request or with the stream.
    Recorded(Result<PathBuf, String>),
}

enum Video {
    /// A new feed starts with nothing decoded; `Some` also shows it as connecting.
    Restart(Option<Option<String>>),
    Frame {
        key: bool,
        data: Vec<u8>,
    },
    Seed(Vec<u8>),
    Record(PathBuf),
    StopRecording,
}

struct Shared {
    hub: Hub,
    /// serve-sim hosts that lend devices by lease have no helper to wake first.
    leased: bool,
    halt: Halt,
    peer: webrtc::Controls,
    poller: Poller,
    video: Mutex<Option<Sender<Video>>>,
    waiting_frames: AtomicUsize,
    input_open: AtomicBool,
    screen: Mutex<Option<Screen>>,
    outbox: Sender<Message>,
    on: Box<dyn Fn(Event) + Send + Sync>,
}

/// Ends its threads and connections when dropped.
pub struct Stream(Arc<Shared>);

impl Drop for Stream {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl Stream {
    /// `pixels` keeps the newest frame. `on` runs on worker threads.
    pub fn open(
        hub: Hub,
        leased: bool,
        pixels: Pixels,
        on: impl Fn(Event) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let (video, frames) = channel();
        let (outbox, inbox) = channel();
        let wire = hub.wire;
        let shared = Arc::new(Shared {
            hub,
            leased,
            halt: Halt::default(),
            peer: webrtc::Controls::default(),
            poller: Poller::new()?,
            video: Mutex::new(Some(video)),
            waiting_frames: AtomicUsize::new(0),
            input_open: AtomicBool::new(false),
            screen: Mutex::new(None),
            outbox,
            on: Box::new(on),
        });
        let spawn = |name: &str, work: Box<dyn FnOnce(&Shared) + Send>| {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new().name(name.into()).spawn(move || work(&shared)).map(drop)
        };
        // If a later spawn fails, drop the stream to wake any workers already started.
        let stream = Self(Arc::clone(&shared));
        spawn("t3-device-decode", Box::new(move |shared| shared.decode(&frames, &pixels)))?;
        match wire {
            Wire::Sim => {
                spawn("t3-device-video", Box::new(Shared::sim_video))?;
                spawn("t3-device-input", Box::new(move |shared| shared.sim_input(&inbox)))?;
            }
            Wire::Emu => {
                spawn("t3-device-stream", Box::new(move |shared| shared.emulator(&inbox)))?
            }
        }
        Ok(stream)
    }

    /// Dropped while the device takes no input, so nothing stale plays back later.
    pub fn send(&self, input: &Input) {
        if self.0.input_open.load(Ordering::Relaxed) {
            let screen = *lock(&self.0.screen);
            input.encode(self.0.hub.wire, screen.as_ref()).into_iter().for_each(|m| self.0.post(m));
        }
    }

    /// Records what the device sends from the next keyframe on, which this asks for.
    pub fn record(&self, to: PathBuf) {
        self.0.push(Video::Record(to));
        self.0.ask_for_keyframe();
    }

    pub fn stop_recording(&self) {
        self.0.push(Video::StopRecording);
    }
}

fn keyframe_request() -> Message {
    Message::text(json!({ "type": "reset-video", "ack": false }).to_string())
}

/// Why a feed or socket ended.
enum End {
    Stopped,
    Retry(Option<String>),
    Fail(String),
    Unauthorized,
}

impl Shared {
    fn say(&self, event: Event) {
        if !self.halt.stopped() {
            (self.on)(event);
        }
    }

    fn stop(&self) {
        self.halt.stop();
        self.peer.stop.notify_one();
        lock(&self.video).take();
        let _ = self.poller.notify();
    }

    fn fail(&self, last: Event) {
        self.input(false, None);
        self.say(last);
        self.stop();
    }

    fn push(&self, video: Video) {
        if let Some(sender) = &*lock(&self.video) {
            if matches!(video, Video::Frame { .. }) {
                self.waiting_frames.fetch_add(1, Ordering::Relaxed);
            }
            let _ = sender.send(video);
        }
    }

    fn post(&self, message: Message) {
        let _ = self.outbox.send(message);
        let _ = self.poller.notify();
    }

    fn ask_for_keyframe(&self) {
        if self.peer.active.load(Ordering::Relaxed) {
            self.peer.keyframe.notify_one();
            return;
        }
        match self.hub.wire {
            // A simulator may take minutes to send its next one; asking for the feed again brings
            // one at once.
            Wire::Sim => self.halt.cut(),
            Wire::Emu => self.post(keyframe_request()),
        }
    }

    fn behind(&self) -> bool {
        self.waiting_frames.load(Ordering::Relaxed) > LATE_FRAMES
    }

    fn input(&self, connected: bool, detail: Option<String>) {
        self.input_open.store(connected, Ordering::Relaxed);
        self.say(Event::Input { connected, detail });
    }

    /// Runs feeds until one says to stop. Returns false when the stream is over.
    fn settle(&self, end: End, retry: impl FnOnce(Option<String>)) -> bool {
        match end {
            End::Stopped => false,
            End::Fail(why) => {
                self.fail(Event::Failed(why));
                false
            }
            End::Unauthorized => {
                self.fail(Event::Unauthorized);
                false
            }
            End::Retry(detail) => {
                if self.halt.stopped() {
                    return false;
                }
                retry(detail);
                self.halt.pause(RETRY_DELAY)
            }
        }
    }

    fn reconnecting(&self, detail: Option<String>) {
        self.push(Video::Restart(Some(detail)));
    }

    fn sim_video(&self) {
        while self.settle(self.read_sim(), |detail| self.reconnecting(detail)) {}
    }

    fn read_sim(&self) -> End {
        let agent = net::agent(FIRST_FRAME);
        if !self.halt.guard(&agent) {
            return End::Stopped;
        }
        let mut answer = match self.hub.get(&agent, "/helper/{device}/stream.avcc") {
            Ok(answer) => answer,
            Err(ureq::Error::Timeout(_)) => return End::Retry(Some(SILENT.into())),
            Err(error) => return End::Retry(Some(error.to_string())),
        };
        match answer.status().as_u16() {
            200..=299 => {}
            401 | 403 => return End::Unauthorized,
            404 if self.leased => {
                return End::Fail(
                    "This device is no longer available. Open it again to continue.".into(),
                );
            }
            status => {
                let body: Value = answer.body_mut().read_json().unwrap_or_default();
                if status == 409
                    && body["error"] == "stream_transport_locked"
                    && body["transport"] == "webrtc"
                {
                    self.reconnecting(None);
                    self.webrtc(self.webrtc_settings().unwrap_or_default());
                    return End::Stopped;
                }
                return End::Retry(Some(format!("stream {status}")));
            }
        }
        let mut body = answer.into_body().into_reader();
        let mut config = None;
        self.push(Video::Restart(None));
        loop {
            match protocol::read_sim_chunk(&mut body) {
                Ok(None) => return End::Retry(None),
                Err(error) => {
                    let silent = error.kind() == ErrorKind::TimedOut;
                    return End::Retry(silent.then(|| SILENT.into()));
                }
                Ok(Some(SimChunk::Description(record))) => {
                    config = AvcConfig::parse(&record);
                    self.push(Video::Restart(None));
                }
                Ok(Some(SimChunk::Frame { key, data })) => {
                    if self.behind() {
                        return End::Retry(Some("Video decoder fell behind. Reconnecting…".into()));
                    }
                    if let Some(data) = config.as_ref().and_then(|c| c.annex_b(key, &data)) {
                        self.push(Video::Frame { key, data });
                    }
                }
                Ok(Some(SimChunk::Seed(jpeg))) => self.push(Video::Seed(jpeg)),
                Ok(Some(SimChunk::LeaseEnd(reason))) => {
                    return End::Fail(format!("Device lease ended: {reason}"));
                }
                Ok(Some(SimChunk::Other)) => {}
            }
        }
    }

    fn sim_input(&self, inbox: &Receiver<Message>) {
        if !self.leased {
            self.wake_helper();
        }
        let url = self.hub.socket_url("/helper/ws?device={device}");
        let mut admitted = false;
        loop {
            let end = self.socket(&url, inbox, |message| {
                let Some(Message::Binary(bytes)) = message else { return };
                match bytes.split_first() {
                    Some((0x83, _)) => admitted = true,
                    Some((0x82, config)) => {
                        let Ok(screen) = serde_json::from_slice::<Screen>(config) else { return };
                        *lock(&self.screen) = Some(screen);
                        self.say(Event::Screen(screen));
                    }
                    _ => return,
                }
                if admitted {
                    let blocked = lock(&self.screen).is_some_and(|screen| screen.input_unavailable);
                    let detail = blocked.then(|| "Simulator input is unavailable".to_owned());
                    self.input(!blocked, detail);
                }
            });
            admitted = false;
            if !self.settle(end, |detail| self.input(false, detail)) {
                return;
            }
        }
    }

    /// serve-sim takes input only once its helper captures the screen, and only the MJPEG route
    /// reliably starts that. One chunk of it is enough.
    fn wake_helper(&self) {
        use std::io::Read;
        let agent = net::agent(Duration::from_secs(2));
        if let Ok(answer) = self.hub.get(&agent, "/helper/{device}/stream.mjpeg") {
            let _ = answer.into_body().into_reader().read(&mut [0; 512]);
        }
        agent.shutdown();
    }

    fn emulator(&self, inbox: &Receiver<Message>) {
        let url = self.hub.socket_url("/ws?device={device}&frame-meta=1");
        while !self.halt.stopped() {
            if let Some(settings) = self.webrtc_settings() {
                return std::thread::scope(|scope| {
                    scope.spawn(|| self.webrtc(settings));
                    self.emulator_input(inbox);
                });
            }
            let end = self.socket(&url, inbox, |message| match message {
                None => {
                    self.push(Video::Restart(None));
                    self.input(true, None);
                }
                Some(Message::Binary(packet)) => {
                    if self.behind() {
                        self.push(Video::Restart(Some(Some("Video decoder restarted.".into()))));
                        self.ask_for_keyframe();
                        return;
                    }
                    let (key, data) = protocol::read_emu_packet(packet);
                    self.push(Video::Frame { key, data: data.to_vec() });
                }
                Some(Message::Text(text)) => {
                    let note: Value = serde_json::from_str(text).unwrap_or_default();
                    if note["type"] == "video-session" {
                        self.push(Video::Restart(None));
                        self.ask_for_keyframe();
                    }
                }
                _ => {}
            });
            let retry = |detail: Option<String>| {
                self.input(false, detail.clone());
                self.reconnecting(detail);
            };
            if !self.settle(end, retry) {
                return;
            }
        }
    }

    fn emulator_input(&self, inbox: &Receiver<Message>) {
        let url = self.hub.socket_url("/ws?device={device}&video=0");
        while !self.halt.stopped() {
            let end = self.socket(&url, inbox, |message| {
                if message.is_none() {
                    self.input(true, None);
                }
            });
            if !self.settle(end, |detail| self.input(false, detail)) {
                return;
            }
        }
    }

    // A hub can accept TCP and then never answer the upgrade. Keep the handshake
    // interruptible too, before the socket is registered with the input poller.
    fn handshake(
        &self,
        url: &str,
        redirects: u8,
    ) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, End> {
        let refused = || End::Retry(Some("input socket refused".into()));
        let mut request = url.into_client_request().map_err(|_| refused())?;
        // The proof names the address the server sees, which is the plain HTTP one.
        for (name, value) in self.hub.signer.headers("GET", &url.replacen("ws", "http", 1)) {
            if let Ok(value) = HeaderValue::from_str(&value) {
                request.headers_mut().insert(name, value);
            }
        }
        let uri = request.uri().clone();
        let host = uri.host().ok_or_else(refused)?.trim_matches(['[', ']']);
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("wss") { 443 } else { 80 });
        let addresses = (host, port).to_socket_addrs().map_err(|_| refused())?;
        let until = Instant::now() + FIRST_FRAME;
        for address in addresses {
            if self.halt.stopped() {
                return Err(End::Stopped);
            }
            let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_secs(3)) else {
                continue;
            };
            stream.set_nonblocking(true).map_err(|_| refused())?;
            stream.set_nodelay(true).map_err(|_| refused())?;
            let mut answer = tungstenite::client_tls(request, stream);
            loop {
                match answer {
                    Ok((socket, _)) => return Ok(socket),
                    Err(HandshakeError::Failure(tungstenite::Error::Http(response))) => {
                        if matches!(response.status().as_u16(), 401 | 403) {
                            return Err(End::Unauthorized);
                        }
                        // Follow hub redirects without carrying credentials to another origin.
                        if redirects > 0
                            && response.status().is_redirection()
                            && let Some(location) = response.headers().get("location")
                            && let Ok(url) = location.to_str()
                            && let Ok(target) = url.parse::<tungstenite::http::Uri>()
                            && target.scheme() == uri.scheme()
                            && target.authority() == uri.authority()
                        {
                            return self.handshake(url, redirects - 1);
                        }
                        return Err(refused());
                    }
                    Err(HandshakeError::Interrupted(waiting)) if Instant::now() < until => {
                        if !self.halt.pause(Duration::from_millis(20)) {
                            return Err(End::Stopped);
                        }
                        answer = waiting.handshake();
                    }
                    Err(_) => return Err(refused()),
                }
            }
        }
        Err(refused())
    }

    /// Runs one socket to its end, sending what arrives in `inbox`. `on` hears `None` when it
    /// opens, then each message.
    fn socket(
        &self,
        url: &str,
        inbox: &Receiver<Message>,
        mut on: impl FnMut(Option<&Message>),
    ) -> End {
        let mut socket = match self.handshake(url, 3) {
            Ok(socket) => socket,
            Err(end) => return end,
        };
        if let Err(error) = tcp(&socket).and_then(|stream| {
            // SAFETY: deleted below, before the socket drops.
            unsafe { self.poller.add(stream, Readiness::none(0)) }
        }) {
            return End::Retry(Some(error.to_string()));
        }
        inbox.try_iter().for_each(drop);
        let end = self.pump(&mut socket, inbox, &mut on);
        if let Ok(stream) = tcp(&socket) {
            let _ = self.poller.delete(stream);
        }
        end
    }

    fn pump(
        &self,
        socket: &mut WebSocket<MaybeTlsStream<TcpStream>>,
        inbox: &Receiver<Message>,
        on: &mut impl FnMut(Option<&Message>),
    ) -> End {
        use tungstenite::Error;
        let blocked =
            |error: &Error| matches!(error, Error::Io(e) if e.kind() == ErrorKind::WouldBlock);
        let mut events = Events::new();
        on(None);
        loop {
            // TLS can hold decrypted bytes the poller cannot see, so read until it would block.
            loop {
                if self.halt.stopped() {
                    let _ = socket.close(None).and_then(|()| socket.flush());
                    return End::Stopped;
                }
                match socket.read() {
                    Ok(Message::Close(frame)) => {
                        let Some(frame) = frame else { return End::Retry(None) };
                        let reason = if self.peer.active.load(Ordering::Relaxed) {
                            String::new()
                        } else {
                            frame.reason.to_string()
                        };
                        return match u16::from(frame.code) {
                            4001 => End::Fail(format!(
                                "Device lease ended: {}",
                                if reason.is_empty() { "ended" } else { &reason }
                            )),
                            1008 | 4401 => End::Unauthorized,
                            code if reason.is_empty() => End::Retry(Some(format!("closed {code}"))),
                            _ => End::Retry(Some(reason)),
                        };
                    }
                    Ok(message) => on(Some(&message)),
                    Err(error) if blocked(&error) => break,
                    Err(error) => return End::Retry(Some(error.to_string())),
                }
            }
            for message in inbox.try_iter() {
                if let Err(error) = socket.write(message)
                    && !blocked(&error)
                {
                    return End::Retry(Some(error.to_string()));
                }
            }
            let unsent = match socket.flush() {
                Ok(()) => false,
                Err(error) if blocked(&error) => true,
                Err(error) => return End::Retry(Some(error.to_string())),
            };
            events.clear();
            let waited = tcp(socket)
                .and_then(|stream| self.poller.modify(stream, Readiness::new(0, true, unsent)))
                .and_then(|()| self.poller.wait(&mut events, None));
            if let Err(error) = waited {
                return End::Retry(Some(error.to_string()));
            }
        }
    }

    fn decode(&self, inbox: &Receiver<Video>, pixels: &Pixels) {
        let mut decoder = None;
        let mut spare = Vec::new();
        let mut size = (0, 0);
        // Set while nothing has been shown since the last connect.
        let mut deadline = Some(Instant::now() + FIRST_FRAME);
        let mut recorder: Option<Recorder> = None;
        let mut peer_failure: Option<String> = None;
        let finish = |recorder: &mut Option<Recorder>| {
            if let Some(recorder) = recorder.take() {
                (self.on)(Event::Recorded(recorder.finish()));
            }
        };
        loop {
            let message = match deadline {
                Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match message {
                Err(RecvTimeoutError::Disconnected) => return finish(&mut recorder),
                Err(RecvTimeoutError::Timeout) => {
                    finish(&mut recorder);
                    let why =
                        peer_failure.as_deref().unwrap_or("No video received from the device.");
                    return self.fail(Event::Failed(format!("{why} Reconnect to try again.")));
                }
                Ok(Video::Restart(status)) => {
                    decoder = None;
                    peer_failure = None;
                    if let Some(detail) = status {
                        deadline.get_or_insert_with(|| Instant::now() + FIRST_FRAME);
                        if self.peer.active.load(Ordering::Relaxed) {
                            peer_failure = detail.clone();
                        }
                        self.say(Event::Connecting(detail));
                    }
                }
                Ok(Video::Record(to)) => match Recorder::create(to) {
                    Ok(new) => recorder = Some(new),
                    Err(error) => (self.on)(Event::Recorded(Err(error))),
                },
                Ok(Video::StopRecording) => finish(&mut recorder),
                Ok(Video::Seed(jpeg)) => {
                    if decoder.is_none()
                        && let Some((width, height, rgba)) = read_jpeg(&jpeg)
                    {
                        spare = pixels.replace(width, height, rgba);
                        if deadline.take().is_some() {
                            self.say(Event::Streaming);
                        }
                    }
                }
                Ok(Video::Frame { key, data }) => {
                    let behind = self.waiting_frames.fetch_sub(1, Ordering::Relaxed) > 1;
                    if decoder.is_none() && key {
                        match FrameDecoder::new() {
                            Ok(new) => decoder = Some(new),
                            Err(why) => return self.fail(Event::Failed(why)),
                        }
                    }
                    let Some(decoding) = &mut decoder else { continue };
                    // With another frame already waiting, this one would never be seen.
                    match decoding.decode(&data, (!behind).then_some(&mut spare)) {
                        Ok(Some((width, height))) => {
                            if let Some(recorder) = &mut recorder {
                                recorder.push(key, &data, (width, height));
                            }
                            if behind {
                                continue;
                            }
                            spare = pixels.replace(width, height, std::mem::take(&mut spare));
                            if self.peer.active.load(Ordering::Relaxed) {
                                peer_failure = None;
                                self.peer.presented.notify_one();
                            }
                            if self.hub.wire == Wire::Emu && size != (width, height) {
                                size = (width, height);
                                self.emulator_screen(width as f32, height as f32);
                            }
                            if deadline.take().is_some() {
                                self.say(Event::Streaming);
                            }
                        }
                        Ok(None) => {}
                        Err(_) => {
                            decoder = None;
                            deadline.get_or_insert_with(|| Instant::now() + FIRST_FRAME);
                            self.say(Event::Connecting(Some("Video decoder restarted.".into())));
                            self.ask_for_keyframe();
                        }
                    }
                }
            }
        }
    }

    /// Android reports no orientation, so the picture's shape tells it.
    fn emulator_screen(&self, width: f32, height: f32) {
        let orientation =
            if width > height { Orientation::LandscapeLeft } else { Orientation::Portrait };
        let screen = Screen { width, height, orientation, input_unavailable: false };
        *lock(&self.screen) = Some(screen);
        self.say(Event::Screen(screen));
    }
}

const SILENT: &str = "Device stream stopped receiving video. Reconnecting…";

fn tcp(socket: &WebSocket<MaybeTlsStream<TcpStream>>) -> std::io::Result<&TcpStream> {
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => Ok(stream),
        MaybeTlsStream::Rustls(stream) => Ok(&stream.sock),
        _ => Err(std::io::Error::other("unsupported TLS stream")),
    }
}

fn read_jpeg(jpeg: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::{
        bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
    };
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let rgba = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    Some((width as u32, height as u32, rgba))
}

#[cfg(test)]
#[path = "../examples/server/mod.rs"]
mod server;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{HardwareButton, Touch};
    use t3_cloud::Signer;

    fn open(fake: &server::Fake, wire: Wire, token: &str) -> (Stream, Receiver<Event>, Pixels) {
        let hub = Hub {
            base: format!("http://{}/api/device-hub", fake.address),
            signer: Signer::bearer(token),
            host: "local".into(),
            device: "one two".into(),
            wire,
        };
        let (events, inbox) = channel();
        let pixels = Pixels::new();
        let stream = Stream::open(hub, true, pixels.clone(), move |event| {
            let _ = events.send(event);
        });
        (stream.unwrap(), inbox, pixels)
    }

    fn wait(events: &Receiver<Event>, want: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = events.recv_timeout(Duration::from_secs(20)).expect("the event arrives");
            if want(&event) {
                return event;
            }
        }
    }

    fn heard(fake: &server::Fake, what: &str) {
        let until = Instant::now() + Duration::from_secs(5);
        while !fake.heard.lock().unwrap().iter().any(|line| line.contains(what)) {
            assert!(Instant::now() < until, "{what} never reached the hub");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_simulator_streams_takes_input_and_records() {
        let fake = server::start(Value::Null, 20);
        let (stream, events, pixels) = open(&fake, Wire::Sim, "token");
        wait(&events, |event| *event == Event::Streaming);
        assert_eq!(pixels.size(), (360, 780));
        stream.send(&Input::Touch(Touch::Down, 0.5, 0.25));
        heard(&fake, r#"sim 3 {"type":"begin","x":0.5,"y":0.25}"#);

        let path = std::env::temp_dir().join(format!("t3-device-test-{}.mp4", std::process::id()));
        stream.record(path.clone());
        wait(&events, |event| *event == Event::Streaming);
        std::thread::sleep(Duration::from_millis(200));
        stream.stop_recording();
        let done = wait(&events, |event| matches!(event, Event::Recorded(_)));
        assert_eq!(done, Event::Recorded(Ok(path.clone())));
        let video = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let mdat = u64::from_be_bytes(video[32..40].try_into().unwrap()) as usize;
        assert_eq!(&video[24 + mdat + 4..][..4], b"moov", "the index follows the video");
    }

    #[test]
    fn an_emulator_streams_and_takes_input_on_one_socket() {
        let fake = server::start(Value::Null, 5);
        let (stream, events, pixels) = open(&fake, Wire::Emu, "token");
        let screen = wait(&events, |event| matches!(event, Event::Screen(_)));
        let Event::Screen(screen) = screen else { unreachable!() };
        assert_eq!((screen.width, screen.height), (360.0, 800.0));
        wait(&events, |event| *event == Event::Streaming);
        assert_eq!(pixels.size(), (360, 800));
        stream.send(&Input::Button(HardwareButton::Recents));
        heard(&fake, r#"emu {"type":"recents"}"#);
    }

    #[test]
    fn refusals_end_the_stream_with_a_reason() {
        let fake = server::start(Value::Null, 1);
        let (_stream, events, _) = open(&fake, Wire::Sim, "wrong");
        wait(&events, |event| *event == Event::Unauthorized);

        *fake.refuse.lock().unwrap() = Some((404, String::new()));
        let (_stream, events, _) = open(&fake, Wire::Sim, "token");
        wait(
            &events,
            |event| matches!(event, Event::Failed(text) if text.contains("no longer available")),
        );
    }

    #[test]
    fn a_locked_simulator_tries_an_offer_even_without_settings_and_handles_auth_failure() {
        let fake = server::start(Value::Null, 1);
        let locked = r#"{"error":"stream_transport_locked","transport":"webrtc"}"#;
        *fake.refuse.lock().unwrap() = Some((409, locked.into()));
        let (_stream, events, _) = open(&fake, Wire::Sim, "token");
        wait(&events, |event| *event == Event::Unauthorized);
        heard(&fake, "/helper/one%20two/webrtc/offer?hostId=local");
    }

    #[test]
    fn webrtc_streams_video_keeps_input_and_releases_the_viewer_on_drop() {
        for (wire, height, path) in [
            (Wire::Sim, 780, "/helper/one%20two/webrtc/offer?hostId=local"),
            (Wire::Emu, 800, "/serve-emu/webrtc/offer?device=one%20two&hostId=local"),
        ] {
            let fake = server::start(Value::Null, 40);
            *fake.webrtc.lock().unwrap() = Some(json!({"transport":"webrtc"}));
            let (stream, events, pixels) = open(&fake, wire, "token");
            wait(&events, |event| *event == Event::Streaming);
            heard(&fake, path);
            assert_eq!(pixels.size(), (360, height));
            let first = pixels.to_png().unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            while first == pixels.to_png().unwrap() {
                assert!(Instant::now() < until, "the picture stopped moving");
                std::thread::sleep(Duration::from_millis(30));
            }
            if wire == Wire::Emu {
                heard(&fake, "/ws?device=one%20two&video=0&hostId=local");
                stream.send(&Input::Button(HardwareButton::Recents));
                heard(&fake, r#"emu {"type":"recents"}"#);
            } else {
                stream.send(&Input::Touch(Touch::Down, 0.5, 0.25));
                heard(&fake, r#"sim 3 {"type":"begin","x":0.5,"y":0.25}"#);
            }
            drop(stream);
            heard(&fake, &path.replace("/offer", "/close"));
            heard(&fake, "released viewer");
            while events.recv_timeout(Duration::from_secs(5)).is_ok() {}
            assert_eq!(events.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
        }
    }

    #[test]
    fn relay_only_without_a_relay_fails_without_an_offer() {
        let fake = server::start(Value::Null, 1);
        *fake.webrtc.lock().unwrap() =
            Some(json!({"transport":"webrtc", "iceTransportPolicy":"relay"}));
        let (_stream, events, _) = open(&fake, Wire::Emu, "token");
        let event = wait(&events, |event| matches!(event, Event::Failed(_)));
        assert_eq!(event, Event::Failed("Could not set up the device video relay.".into()));
        assert!(!fake.heard.lock().unwrap().iter().any(|line| line.contains("/offer")));
    }

    #[test]
    fn invalid_webrtc_answer_is_not_echoed_and_releases_the_viewer() {
        let fake = server::start(json!({"badAnswer":true}), 1);
        *fake.webrtc.lock().unwrap() = Some(json!({"transport":"webrtc"}));
        let (stream, events, _) = open(&fake, Wire::Emu, "token");
        assert!(!format!("{:?}", stream.0.hub).contains("token"));
        let event =
            wait(&events, |event| matches!(event, Event::Connecting(Some(_)) | Event::Failed(_)));
        assert_eq!(
            event,
            Event::Connecting(Some("Device stream returned an invalid answer.".into()))
        );
        heard(&fake, "released viewer");
    }

    #[test]
    fn dropping_webrtc_interrupts_an_unanswered_input_handshake() {
        let fake = server::start(json!({"stallInput":true}), 1);
        *fake.webrtc.lock().unwrap() = Some(json!({"transport":"webrtc"}));
        let (stream, events, _) = open(&fake, Wire::Emu, "token");
        heard(&fake, "waiting for upgrade");
        wait(&events, |event| *event == Event::Streaming);
        drop(stream);
        heard(&fake, "released viewer");
        while events.recv_timeout(Duration::from_secs(3)).is_ok() {}
        assert_eq!(events.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn recording_ignores_a_truncated_sequence_header() {
        let path = std::env::temp_dir().join(format!("t3-bad-sps-{}.mp4", std::process::id()));
        let mut recorder = Recorder::create(path).unwrap();
        recorder.push(true, &[0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65, 1], (360, 780));
        assert_eq!(recorder.finish(), Err("No video was recorded.".into()));
    }

    #[test]
    fn moving_a_view_keeps_its_stream_until_the_last_view_closes() {
        use crate::{live, model::ServiceState, state};
        use rune::{AppSpec, Env, el};
        use t3_core::{App, Environment, ThreadRef};

        let size = (400.0, 600.0);
        let scene = rune::App::new(AppSpec::new("Device", size, App::default, |_, _| el()));
        let handle = scene.handle();
        let mut rt = scene.headless_runtime(size, Env::default());
        let app = &mut rt.state;
        app.handle = Some(handle);
        state::register(app);
        let thread = ThreadRef { environment: "studio".into(), thread: "one".into() };
        let key = ("local".into(), "phone".into());
        let fake = server::start(Value::Null, 1);
        let client = t3_rpc::Client::connect(&format!("ws://{}/ws", fake.address), |_| {}).unwrap();
        app.environments.insert(
            thread.environment.clone(),
            Environment {
                label: "Studio".into(),
                http_base: format!("http://{}", fake.address),
                access_token: "token".into(),
                client,
            },
        );
        state::environment_mut(app, &thread.environment).state = ServiceState::read(json!({
            "sessions":[{"threadId":"one","hostId":"local","deviceId":"phone","openedAt":"1"}],
            "devices":[{"hostId":"local","id":"phone","name":"Phone","platform":"ios"}]
        }))
        .unwrap();
        state::select(app, &thread, key.clone());
        live::start(app, &thread);
        live::end(app, &thread, &key);
        live::start(app, &thread);
        rt.frame(0.016);
        assert_eq!(rt.state.get::<state::Devices>().next_stream, 1);
        assert!(live::live(&rt.state, &thread).is_some());
        live::end(&mut rt.state, &thread, &key);
        rt.frame(0.016);
        assert!(live::live(&rt.state, &thread).is_none());
    }

    #[test]
    fn dropping_a_quiet_stream_ends_its_threads() {
        let fake = server::start(Value::Null, 1);
        let (stream, events, _) = open(&fake, Wire::Sim, "token");
        wait(&events, |event| *event == Event::Streaming);
        drop(stream);
        let left = std::iter::from_fn(|| match events.recv_timeout(Duration::from_secs(5)) {
            Err(RecvTimeoutError::Timeout) => panic!("a worker is still running"),
            event => event.ok(),
        });
        left.for_each(drop);
    }
}
