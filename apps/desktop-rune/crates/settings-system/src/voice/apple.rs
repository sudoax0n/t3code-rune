//! Only the bundled helper receives the recording, on its standard input.
use std::io::Write;
use std::process::{Command, Stdio};

use super::{App, Tx, Voice, speech};

const UNAVAILABLE: &str = "Apple Speech is not available on this Mac.";
const FAILED: &str = "Apple Speech could not transcribe.";

fn run(argument: &str, wav: Option<&[u8]>) -> Result<String, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err(UNAVAILABLE);
    }
    let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
    let helper = exe.parent().ok_or(UNAVAILABLE)?.join("../Resources/t3-apple-speech");
    let mut child = Command::new(helper)
        .arg(argument)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| UNAVAILABLE)?;
    let mut input = child.stdin.take().ok_or(FAILED)?;
    let sent = input.write_all(wav.unwrap_or_default());
    drop(input);
    let result = child.wait_with_output().map_err(|_| FAILED)?;
    response(result.status.code(), sent.is_ok(), result.stdout)
}

fn response(code: Option<i32>, sent: bool, output: Vec<u8>) -> Result<String, &'static str> {
    match code {
        Some(0) if sent => String::from_utf8(output).map_err(|_| FAILED),
        Some(2) => {
            Err("Apple Speech does not support this language. Choose another in Settings → Voice.")
        }
        Some(4) => Err(
            "Apple Speech could not install this language. Check your connection and try again.",
        ),
        Some(3) => Err(UNAVAILABLE),
        _ => Err(FAILED),
    }
}

pub(super) fn probe(app: &App) {
    let Some(handle) = app.handle.clone() else { return };
    std::thread::spawn(move || {
        if let Ok(list) = run("locales", None) {
            let locales =
                list.trim().split(',').filter(|s| !s.is_empty()).map(String::from).collect();
            handle.update(move |app: &mut App, _: &mut Tx| {
                app.get_mut::<Voice>().apple_locales = locales;
            });
        }
    });
}

pub(super) fn transcribe(samples: &[f32], language: &str) -> Result<String, &'static str> {
    run(language, Some(&speech::wav(samples)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_or_incomplete_recordings_never_return_partial_output() {
        for (code, expected) in [(2, "support"), (3, "available"), (4, "install")] {
            let error = response(Some(code), true, b"private".to_vec()).unwrap_err();
            assert!(error.contains(expected));
            assert!(!error.contains("private"));
        }
        assert_eq!(response(Some(0), false, b"partial".to_vec()), Err(FAILED));
    }
}
