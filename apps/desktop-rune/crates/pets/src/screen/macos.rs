//! Capture into a private, short-lived folder. Only the foreground window is used for a watch.
use std::os::unix::fs::DirBuilderExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rune::privacy::{self, Permission};
use serde::Deserialize;

use super::{AtomicBool, Frame, Ordering, Window};

#[derive(Deserialize)]
struct Active {
    id: u32,
    pid: u32,
    title: String,
    text: Option<String>,
    bounds: [f64; 4],
}

fn run(command: &mut Command, cancelled: &AtomicBool) -> Option<Vec<u8>> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return Some(child.wait_with_output().ok()?.stdout);
            }
            Ok(None)
                if !cancelled.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn active(text: bool, cancelled: &AtomicBool) -> Option<Active> {
    let script = include_str!("window.jxa.js");
    let bytes = run(
        Command::new("/usr/bin/osascript").args([
            "-l",
            "JavaScript",
            "-e",
            script,
            if text { "text" } else { "image" },
            &std::process::id().to_string(),
        ]),
        cancelled,
    )?;
    let active: Active = serde_json::from_slice(&bytes).ok()?;
    (active.pid != std::process::id()).then_some(active)
}

/// Only read labels when the window has settled and this picture is going to the bot.
pub(super) fn with_labels(mut window: Window, cancelled: &AtomicBool) -> Window {
    if !cancelled.load(Ordering::Acquire)
        && privacy::status(Permission::Accessibility).is_granted()
        && let Some(current) = active(true, cancelled)
        && window.key == format!("{}:{}:{}", current.pid, current.id, current.title)
    {
        window.text = current.text;
    }
    window
}

pub(super) fn capture(display: [i32; 4], watching: bool, cancelled: &AtomicBool) -> Option<Frame> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    if !privacy::status(Permission::ScreenRecording).is_granted() {
        return None;
    }
    let mut command = Command::new("/usr/sbin/screencapture");
    command.args(["-x", "-o", "-t", "jpg"]);
    let window = if !watching {
        let [x, y, w, h] = display;
        command.arg(format!("-R{x},{y},{w},{h}"));
        None
    } else {
        let active = active(false, cancelled)?;
        command.args(["-l", &active.id.to_string()]);
        let [x, y, w, h] = active.bounds;
        let center = [(x + w / 2.0) as i32, (y + h / 2.0) as i32];
        if !super::on_display(center, display) {
            return None;
        }
        Some(Window {
            key: format!("{}:{}:{}", active.pid, active.id, active.title),
            right: (x + w) as i32,
            center,
            title: active.title,
            text: active.text,
        })
    };
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let folder = std::env::temp_dir().join(format!("pet-{}", t3_store::new_id()));
    std::fs::DirBuilder::new().mode(0o700).create(&folder).ok()?;
    let path = folder.join("screen.jpg");
    let bytes = run(command.arg(&path), cancelled).and_then(|_| std::fs::read(&path).ok());
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&folder);
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    if let Some(window) = &window {
        let current = active(false, cancelled)?;
        if window.key != format!("{}:{}:{}", current.pid, current.id, current.title) {
            return None;
        }
    }
    let (width, height, pixels) =
        rune::raster_rgba_contain(&bytes?, 1920, 1200, rune::ImageLimits::new()).ok()?;
    Frame::new(width, height, pixels, window)
}
