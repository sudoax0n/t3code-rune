//! Niri 25.11 added caller-selected paths and a notification once the PNG is complete.
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::Picture;

const LIMIT: Duration = Duration::from_secs(5);

fn send(socket: &Path, message: Value) -> Option<BufReader<UnixStream>> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_write_timeout(Some(LIMIT)).ok()?;
    stream.set_read_timeout(Some(LIMIT)).ok()?;
    writeln!(stream, "{message}").ok()?;
    Some(BufReader::new(stream))
}

fn line(stream: &mut BufReader<UnixStream>) -> Option<Value> {
    let mut bytes = Vec::new();
    stream.take(4 * 1024 * 1024).read_until(b'\n', &mut bytes).ok()?;
    if bytes.last() != Some(&b'\n') {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn request(socket: &Path, message: Value) -> Option<Value> {
    line(&mut send(socket, message)?)?.get("Ok").cloned()
}

fn wait(events: &mut BufReader<UnixStream>, matches: impl Fn(&Value) -> bool) -> Option<()> {
    let started = Instant::now();
    while started.elapsed() < LIMIT {
        if matches(&line(events)?) {
            return Some(());
        }
    }
    None
}

pub(super) fn supported(socket: &Path) -> bool {
    request(socket, json!("Version"))
        .as_ref()
        .and_then(version)
        .is_some_and(|version| version >= (25, 11))
}

fn version(version: &Value) -> Option<(u32, u32)> {
    let version = version["Version"].as_str()?.trim_start_matches("niri ");
    let mut components = version.split('.');
    let major: u32 = components.next()?.parse().ok()?;
    let minor = components.next()?.split(|c: char| !c.is_ascii_digit()).next()?;
    Some((major, minor.parse().ok()?))
}

fn capture_to(socket: &Path, path: &Path) -> Option<Picture> {
    let mut events = send(socket, json!("EventStream"))?;
    wait(&mut events, |event| event["WindowsChanged"].is_object())?;
    let focus = request(socket, json!("FocusedWindow"))?;
    let window = &focus["FocusedWindow"];
    let id = window["id"].as_u64()?;
    let path = path.to_str()?;
    request(
        socket,
        json!({"Action": {"ScreenshotWindow": {
            "id": id, "write_to_disk": true, "show_pointer": false, "path": path
        }}}),
    )?;
    wait(&mut events, |event| event["ScreenshotCaptured"]["path"] == path)?;
    let png = std::fs::read(path).ok()?;
    if !png.starts_with(super::PNG) {
        return None;
    }
    Some(Picture {
        png,
        name: window["title"].as_str().unwrap_or("Window").to_owned(),
        app_name: window["app_id"].as_str().unwrap_or("Application").to_owned(),
        text: None,
    })
}

pub(super) fn capture(socket: &Path) -> Option<Picture> {
    let folder = super::folder();
    super::private_folder(&folder).ok()?;
    let path =
        folder.join(format!("niri-{}-{}.png", std::process::id(), t3_store::Timestamp::now().0));
    let picture = capture_to(socket, &path);
    let _ = std::fs::remove_file(path);
    picture
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn closed_window_is_a_capture_failure_on_a_supported_compositor() {
        let dir = std::env::temp_dir().join(format!("rune-niri-closed-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let socket = dir.join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let service = std::thread::spawn(move || {
            for reply in [
                json!({"Ok":{"Version":"niri 25.11 (test)"}}),
                json!({"WindowsChanged":{"windows":[]}}),
                json!({"Ok":{"FocusedWindow":{"id":42}}}),
                json!({"Err":"window closed"}),
            ] {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                line(&mut stream).unwrap();
                writeln!(stream.get_mut(), "{reply}").unwrap();
            }
        });
        assert!(supported(&socket));
        assert!(capture_to(&socket, &dir.join("capture.png")).is_none());
        service.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn picks_the_focused_id_and_only_accepts_its_own_completion() {
        let dir = std::env::temp_dir().join(format!("rune-niri-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let socket = dir.join("socket");
        let out = dir.join("capture.png");
        let listener = UnixListener::bind(&socket).unwrap();
        let service = std::thread::spawn(move || {
            let next = || {
                let mut socket = BufReader::new(listener.accept().unwrap().0);
                let message = line(&mut socket).unwrap();
                (socket.into_inner(), message)
            };
            let (mut version, _) = next();
            writeln!(version, "{}", json!({"Ok":{"Version":"25.11"}})).unwrap();
            let (mut events, _) = next();
            writeln!(events, "{}", json!({"WindowsChanged":{"windows":[]}})).unwrap();
            let (mut focus, _) = next();
            writeln!(focus, "{}", json!({"Ok":{"FocusedWindow":{"id":42,"title":"Example"}}}))
                .unwrap();
            let (mut action, request) = next();
            let capture = &request["Action"]["ScreenshotWindow"];
            assert_eq!(capture["id"], 42);
            writeln!(action, "{}", json!({"Ok":"Handled"})).unwrap();
            writeln!(events, "{}", json!({"ScreenshotCaptured":{"path":"other.png"}})).unwrap();
            let path = capture["path"].as_str().unwrap();
            std::fs::write(path, super::super::PNG).unwrap();
            writeln!(events, "{}", json!({"ScreenshotCaptured":{"path":path}})).unwrap();
        });
        assert!(supported(&socket));
        let result = capture_to(&socket, &out);
        service.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(result.unwrap().name, "Example");
    }
}
