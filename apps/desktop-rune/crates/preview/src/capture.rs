//! Screenshots and recordings from server frames or native page snapshots.

use std::io::{Error, ErrorKind, Result, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rune::Tx;
use t3_core::{App, ThreadRef, intent};
use t3_prefs::{client, t};
use t3_ui::{Toast, toast};

use crate::frames::{self, FrameSink};
use crate::indicators::Presses;
use crate::sessions::TabId;
use crate::state::{browser, browser_mut, failed};
use crate::web_tabs::{self, PictureFor};

pub struct Recording {
    /// The recorder stops when this is dropped.
    _stop: Sender<()>,
    id: TabId,
    thread: ThreadRef,
    tab: TabId,
    pub presses: Presses,
    native: Option<FrameSink>,
    pending: bool,
}

/// Where the Electron app keeps them too.
fn folder() -> PathBuf {
    t3_prefs::state_dir().join("browser-artifacts")
}

fn sink(app: &App) -> Option<FrameSink> {
    let live = browser(app).live.as_ref().filter(|live| live.drawn)?;
    Some(live.painter.as_ref()?.sink.clone())
}

pub fn can_capture(app: &App) -> bool {
    web_tabs::is_drawn(app) || sink(app).is_some()
}

pub fn screenshot(app: &mut App, tx: &mut Tx) {
    if web_tabs::is_drawn(app) {
        return web_tabs::take_picture(app, PictureFor::Screenshot);
    }
    let Some(live) = &browser(app).live else { return };
    save_screenshot(
        app,
        tx,
        live.thread.clone(),
        live.tab.clone(),
        sink(app).and_then(|sink| sink.latest()),
    );
}

pub fn save_screenshot(
    app: &mut App,
    tx: &mut Tx,
    thread: ThreadRef,
    tab: TabId,
    frame: Option<Arc<[u8]>>,
) {
    let Some(frame) = frame else {
        return failed(app, tx, "Unable to capture screenshot", "The page has not been drawn yet.");
    };
    save_png(
        app,
        move || frames::png(frame),
        move |app, tx, saved| {
            let current = browser(app);
            if current.shown.as_ref() != Some(&thread)
                || current.tab().is_none_or(|it| it.tab_id != tab)
            {
                return;
            }
            match saved {
                Ok(path) => {
                    let title = t(app, "Screenshot saved", &[]);
                    offer(app, tx, thread, title, path);
                }
                Err(why) => failed(app, tx, "Unable to capture screenshot", &why.to_string()),
            }
        },
    );
}

/// Makes a PNG and writes it to a file, both on another thread.
pub fn save_png(
    app: &App,
    make: impl FnOnce() -> std::result::Result<Vec<u8>, String> + Send + 'static,
    then: impl FnOnce(&mut App, &mut Tx, Result<PathBuf>) + Send + 'static,
) {
    let Some(handle) = app.handle.clone() else {
        return;
    };
    let path = folder().join(format!("screenshot-{}.png", t3_store::new_id()));
    std::thread::spawn(move || {
        let saved = make().map_err(Error::other).and_then(|png| {
            std::fs::create_dir_all(folder())?;
            std::fs::write(&path, png)?;
            Ok(path)
        });
        handle.update(move |app: &mut App, tx: &mut Tx| then(app, tx, saved));
    });
}

pub fn downloaded(app: &mut App, tx: &mut Tx, thread: ThreadRef, path: PathBuf) {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let title = t3_prefs::t!(app, "Downloaded {fileName}", fileName = name);
    offer(app, tx, thread, title, path);
}

fn offer(app: &mut App, tx: &mut Tx, thread: ThreadRef, title: String, path: PathBuf) {
    let (attach, copy, reveal) =
        (t(app, "Attach to chat", &[]), t(app, "Copy path", &[]), t(app, reveal_label(), &[]));
    let (attached, copied) = (path.clone(), path.display().to_string());
    let offer = Toast::success(title)
        .thread(thread.clone())
        .action(attach, move |app, tx| {
            let paths = vec![attached.clone()];
            app.emit(tx, intent::AttachFiles { thread: thread.clone(), paths });
        })
        .action(copy, move |_, tx| t3_ui::copy(tx, copied.clone()))
        .action(reveal, move |app, tx| {
            if let Err(why) = tx.reveal_path(&path) {
                failed(app, tx, "Unable to open folder", &why.to_string());
            }
        });
    toast(app, tx, offer);
}

fn reveal_label() -> &'static str {
    match std::env::consts::OS {
        "macos" => "Reveal in Finder",
        "windows" => "Reveal in File Explorer",
        _ => "Reveal in Files",
    }
}

/// Recording is optional. A web view supplies PNG snapshots and a stream already has JPEGs.
pub fn can_record(app: &App) -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    (web_tabs::is_drawn(app)
        || browser(app).live.as_ref().is_some_and(|live| live.drawn && live.settled))
        && *FOUND.get_or_init(|| {
            let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
            let path = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&path).any(|folder| folder.join(&name).is_file())
        })
}

pub fn toggle_recording(app: &mut App, tx: &mut Tx) {
    if browser(app).recording.is_some() {
        return finish_recording(app, tx);
    }
    let Some((thread, tab)) = browser(app).shown.clone().zip(browser(app).tab()) else { return };
    let Some(handle) = app.handle.clone() else { return };
    let native = tab.is_own();
    let tab = tab.tab_id.clone();
    let source =
        if native && web_tabs::is_drawn(app) { Some(FrameSink::default()) } else { sink(app) };
    let Some(sink) = source else {
        return failed(app, tx, "Unable to start recording", "The page has not been drawn yet.");
    };
    let settings = client::settings(app);
    let rate = settings.browser_recording_frame_rate.clamp(1, 60);
    let presses = Presses::new(settings);
    let id: TabId = format!("recording-{}", t3_store::new_id()).into();
    let path = folder().join(format!("{id}.mp4"));
    let (stop, stopped) = channel();
    browser_mut(app).recording = Some(Recording {
        _stop: stop,
        id: id.clone(),
        thread: thread.clone(),
        tab,
        presses: presses.clone(),
        native: native.then(|| sink.clone()),
        pending: false,
    });
    let ask = handle.clone();
    let request = id.clone();
    let ask_for_frame = move || {
        if native {
            let request = request.clone();
            ask.update(move |app: &mut App, tx| {
                tx.live_only();
                let Some(recording) = &mut browser_mut(app).recording else { return };
                if recording.id != request || recording.pending {
                    return;
                }
                recording.pending = true;
                let (keys, clicks) = (recording.presses.keys, recording.presses.clicks);
                if let Some(page) = web_tabs::shown(app) {
                    if keys || clicks {
                        page.recording_input(request.clone(), keys, clicks);
                    }
                    page.take_picture(request);
                }
            });
        }
    };
    ask_for_frame();
    let mut last_snapshot = None;
    let mut received = Instant::now();
    let capture = move |frame: &Arc<[u8]>| {
        if native {
            // Even an unchanged page returns a new snapshot. A lost callback must not
            // leave the encoder repeating the last picture forever.
            if last_snapshot.as_ref().is_none_or(|last| !Arc::ptr_eq(last, frame)) {
                last_snapshot = Some(frame.clone());
                received = Instant::now();
            } else if received.elapsed() >= Duration::from_secs(5) {
                return Err(Error::other("The page stopped sending snapshots."));
            }
            ask_for_frame();
        }
        Ok(())
    };
    std::thread::spawn(move || {
        let done = record(&sink, &path, rate, &stopped, native, &presses, capture);
        handle.update(move |app: &mut App, tx: &mut Tx| {
            if browser(app).recording.as_ref().is_some_and(|it| it.id == id) {
                finish_recording(app, tx);
            }
            match done {
                Ok(()) => {
                    let title = t(app, "Recording saved", &[]);
                    offer(app, tx, thread, title, path);
                }
                Err(Failure::Start(why)) => {
                    failed(app, tx, "Unable to start recording", &why.to_string())
                }
                Err(Failure::Stop(why)) => {
                    failed(app, tx, "Unable to stop recording", &why.to_string())
                }
            }
        });
    });
}

/// A native tab can replace another without ever opening a stream.
pub fn settle(app: &mut App, tx: &mut Tx) {
    let state = browser(app);
    if let Some(recording) = &state.recording
        && (state.shown.as_ref() != Some(&recording.thread)
            || state.tab().is_none_or(|tab| tab.tab_id != recording.tab))
    {
        finish_recording(app, tx);
    }
}

impl Recording {
    pub fn picture(&mut self, request: &str, png: Option<Vec<u8>>) {
        if &*self.id != request {
            return;
        }
        self.pending = false;
        if let (Some(sink), Some(png)) = (&self.native, png) {
            sink.push(png);
        }
    }

    pub fn input(&self, request: &str, input: &serde_json::Value) {
        if &*self.id != request {
            return;
        }
        if let Some(key) = input["key"].as_str().filter(|s| s.len() <= 48) {
            self.presses.key(key.to_owned());
        }
        if let (Some(x), Some(y)) = (input["x"].as_f64(), input["y"].as_f64()) {
            self.presses.click(x as f32, y as f32);
        }
    }
}

/// Ends the recording, if there is one. A toast says where it went once the file is complete.
pub fn finish_recording(app: &mut App, _: &mut Tx) {
    if let Some(recording) = browser_mut(app).recording.take()
        && recording.native.is_some()
        && (recording.presses.keys || recording.presses.clicks)
    {
        web_tabs::stop_recording_input(app, &recording.tab, recording.id);
    }
}

#[derive(Debug)]
enum Failure {
    Start(Error),
    Stop(Error),
}

fn record(
    sink: &FrameSink,
    path: &Path,
    rate: u32,
    stopped: &Receiver<()>,
    native: bool,
    presses: &Presses,
    capture: impl FnMut(&Arc<[u8]>) -> Result<()>,
) -> std::result::Result<(), Failure> {
    let began = Instant::now();
    while sink.latest().is_none() {
        if began.elapsed() > Duration::from_secs(5)
            || !matches!(
                stopped.recv_timeout(Duration::from_millis(10)),
                Err(RecvTimeoutError::Timeout)
            )
        {
            return Err(Failure::Start(Error::other("The page has not been drawn yet.")));
        }
    }
    let codec = if presses.keys || presses.clicks {
        "pam"
    } else if native {
        "png"
    } else {
        "mjpeg"
    };
    let mut encoder = start(sink, path, rate, codec).map_err(Failure::Start)?;
    let input = encoder.stdin.take().expect("piped ffmpeg input");
    let (progress, updates) = std::sync::mpsc::sync_channel(1);
    let result = std::thread::scope(|scope| {
        // A blocked pipe cannot observe the stop signal. Reap an encoder that stops
        // accepting frames or never finishes after EOF.
        let watcher = scope.spawn(move || supervise(encoder, updates, Duration::from_secs(10)));
        let written = feed(input, sink, rate, stopped, presses, capture, progress);
        let exit = watcher.join().expect("encoder watcher");
        exit.and(written)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result.map_err(Failure::Stop)
}

fn supervise(mut encoder: Child, updates: Receiver<()>, limit: Duration) -> Result<()> {
    let until = loop {
        match updates.recv_timeout(limit) {
            Ok(()) => continue,
            Err(RecvTimeoutError::Timeout) => break Instant::now(),
            Err(RecvTimeoutError::Disconnected) => break Instant::now() + limit,
        }
    };
    loop {
        match encoder.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(Error::other("FFmpeg stopped early.")),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = encoder.kill();
                let _ = encoder.wait();
                return Err(Error::other("FFmpeg stopped responding."));
            }
        }
    }
}

fn start(sink: &FrameSink, path: &Path, rate: u32, codec: &str) -> Result<Child> {
    let first = sink.latest().ok_or(ErrorKind::NotFound)?;
    let (width, height, _) = frames::decode(first).map_err(Error::other)?;
    // The video has one size and H.264 wants it even; a page resized later is fitted into it.
    let (width, height) = ((width & !1).max(2), (height & !1).max(2));
    let fit = format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease,\
         pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p"
    );
    std::fs::create_dir_all(folder())?;
    rune::process::command("ffmpeg")
        .args(["-loglevel", "fatal", "-f", "image2pipe", "-c:v", codec, "-framerate"])
        .arg(rate.to_string())
        .args(["-i", "-", "-vf", &fit, "-c:v", "libx264", "-preset", "veryfast"])
        .args(["-movflags", "+faststart", "-y"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Writes the newest frame at a steady rate. When the encoder falls behind, frames repeat so the
/// video keeps real time.
fn feed(
    mut input: ChildStdin,
    sink: &FrameSink,
    rate: u32,
    stopped: &Receiver<()>,
    presses: &Presses,
    mut capture: impl FnMut(&Arc<[u8]>) -> Result<()>,
    progress: std::sync::mpsc::SyncSender<()>,
) -> Result<()> {
    let mut font = if presses.keys { rune::text::SystemTextEngine::new() } else { None };
    let began = Instant::now();
    let mut written = 0u32;
    loop {
        let due = (began.elapsed().as_secs_f64() * f64::from(rate)) as u32 + 1;
        if let Some(frame) = sink.latest() {
            capture(&frame)?;
            if presses.keys || presses.clicks {
                // PAM carries its own dimensions, so resizing during a recording still works.
                let (width, height, mut rgba) = frames::decode(frame).map_err(Error::other)?;
                presses.draw(font.as_mut(), width, height, &mut rgba);
                let header = format!(
                    "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                );
                for _ in written..due {
                    input.write_all(header.as_bytes())?;
                    input.write_all(&rgba)?;
                }
            } else {
                for _ in written..due {
                    input.write_all(&frame)?;
                }
            }
        }
        let _ = progress.try_send(());
        written = due;
        let next = began + Duration::from_secs_f64(f64::from(due) / f64::from(rate));
        match stopped.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::Session;
    use crate::state::Browser;

    #[cfg(unix)]
    #[test]
    fn a_stalled_encoder_is_reaped_even_while_the_writer_is_stuck() {
        let mut encoder =
            std::process::Command::new("sleep").arg("30").stdin(Stdio::piped()).spawn().unwrap();
        let mut input = encoder.stdin.take().unwrap();
        let (_writer, updates) = channel();
        let error = supervise(encoder, updates, Duration::from_millis(50)).unwrap_err();
        assert_eq!(error.to_string(), "FFmpeg stopped responding.");
        assert_eq!(input.write_all(b"frame").unwrap_err().kind(), ErrorKind::BrokenPipe);
    }

    #[test]
    fn native_frames_stay_with_the_recording_and_switching_tabs_stops_it() {
        let mut app = App::default();
        let thread = ThreadRef { environment: "local".into(), thread: "one".into() };
        let sink = FrameSink::default();
        let (stop, stopped) = channel();
        let mut recording = Recording {
            _stop: stop,
            id: "new".into(),
            thread: thread.clone(),
            tab: "page".into(),
            presses: Presses::new(client::settings(&app)),
            native: Some(sink.clone()),
            pending: true,
        };
        recording.picture("old", Some(vec![0]));
        assert!(recording.pending && sink.latest().is_none());
        recording.picture("new", Some(vec![1]));
        assert_eq!(sink.latest().as_deref(), Some([1].as_slice()));
        let mut browser = Browser::default();
        browser.shown = Some(thread.clone());
        browser.recording = Some(recording);
        browser
            .threads
            .entry(thread.clone())
            .or_default()
            .tabs
            .open_own(Session { tab_id: "page".into(), ..Session::default() });
        app.insert(browser);
        let mut tx = Tx::default();
        settle(&mut app, &mut tx);
        assert!(matches!(stopped.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        browser_mut(&mut app)
            .threads
            .get_mut(&thread)
            .unwrap()
            .tabs
            .open_own(Session { tab_id: "other".into(), ..Session::default() });
        settle(&mut app, &mut tx);
        assert!(matches!(stopped.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }
}
