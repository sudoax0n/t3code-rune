//! Synthesize with the operating system and feed the WAV into the same player as hosted voices.
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const FAILED: &str = "Could not use the system voice.";

fn powershell(script: &str) -> Option<Command> {
    let path = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    Some(command)
}

fn espeak() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(find_espeak).as_ref()
}

fn find_espeak() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for name in ["espeak-ng", "espeak"] {
        for directory in std::env::split_paths(&path).filter(|path| path.is_absolute()) {
            let file = directory.join(name);
            if file.is_file() {
                return Some(file);
            }
        }
    }
    None
}

pub(crate) fn available() -> bool {
    cfg!(any(windows, target_os = "macos")) || espeak().is_some()
}

/// The displayed name and the id accepted by the synthesizer.
pub(crate) fn voices() -> Vec<(String, String)> {
    let mut command = if cfg!(target_os = "macos") {
        let mut say = Command::new("/usr/bin/say");
        say.args(["-v", "?"]);
        say
    } else if cfg!(windows) {
        let Some(command) = powershell(
            r#"
            [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
            Add-Type -AssemblyName System.Speech
            $speaker = New-Object System.Speech.Synthesis.SpeechSynthesizer
            $speaker.GetInstalledVoices() | ForEach-Object { if ($_.Enabled) { $_.VoiceInfo.Name } }
        "#,
        ) else {
            return vec![];
        };
        command
    } else {
        let Some(exe) = espeak() else { return vec![] };
        let mut command = Command::new(exe);
        command.arg("--voices");
        command
    };
    let Ok(output) = command.output() else { return vec![] };
    if !output.status.success() {
        return vec![];
    }
    let mut voices = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let (name, id) = if cfg!(target_os = "macos") {
            let Some((name, locale)) =
                line.split('#').next().unwrap_or_default().trim().rsplit_once(char::is_whitespace)
            else {
                continue;
            };
            (format!("{} ({locale})", name.trim()), name.trim())
        } else if cfg!(windows) {
            (line.to_owned(), line)
        } else {
            let mut parts = line.split_whitespace();
            if !parts.next().is_some_and(|n| n.parse::<u8>().is_ok()) {
                continue;
            }
            let (Some(id), Some(name)) = (parts.next(), parts.nth(1)) else { continue };
            (name.replace('_', " "), id)
        };
        if !id.is_empty() && !voices.iter().any(|(_, known)| known == id) {
            voices.push((name, id.to_owned()));
        }
    }
    voices.sort();
    voices
}

pub(super) fn synthesize(voice: &str, text: &str, stopped: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut output = None;
    let mut command = if cfg!(target_os = "macos") {
        // say needs a seekable file to finish the WAV header.
        let name = format!(
            "rune-speech-{}-{:?}-{}.wav",
            std::process::id(),
            std::thread::current().id(),
            t3_prefs::now_ms()
        );
        let path = std::env::temp_dir().join(name);
        let mut say = Command::new("/usr/bin/say");
        say.args(["--file-format=WAVE", "--data-format=LEI16@22050", "-o"]).arg(&path);
        if !voice.is_empty() {
            say.arg("-v").arg(voice);
        }
        // Without positional arguments say reads standard input.
        output = Some(path);
        say
    } else if cfg!(windows) {
        let mut command = powershell(
            r#"
            $ErrorActionPreference = 'Stop'
            [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
            Add-Type -AssemblyName System.Speech
            $speaker = New-Object System.Speech.Synthesis.SpeechSynthesizer
            if ($env:T3_VOICE) { $speaker.SelectVoice($env:T3_VOICE) }
            $wave = New-Object IO.MemoryStream
            $speaker.SetOutputToWaveStream($wave)
            $speaker.Speak([Console]::In.ReadToEnd())
            $speaker.SetOutputToNull()
            $wave.WriteTo([Console]::OpenStandardOutput())
        "#,
        )
        .ok_or(FAILED)?;
        command.env("T3_VOICE", voice);
        command
    } else {
        let mut command = Command::new(espeak().ok_or(FAILED)?);
        command.args(["--stdin", "--stdout"]);
        if !voice.is_empty() {
            command.arg("-v").arg(voice);
        }
        command
    };
    let result = run(&mut command, text, stopped);
    if let Some(path) = output {
        let wav = result.and_then(|_| std::fs::read(&path).map_err(|_| FAILED.to_owned()));
        let _ = std::fs::remove_file(path);
        return wav;
    }
    result
}

fn run(command: &mut Command, text: &str, stopped: &AtomicBool) -> Result<Vec<u8>, String> {
    // Keep reply text out of shell arguments and process listings.
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)?;
    let mut stdout = child.stdout.take().ok_or(FAILED)?;
    // Drain the WAV concurrently so a full pipe cannot block cancellation.
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    });
    let written = child.stdin.take().ok_or(FAILED)?.write_all(text.as_bytes());
    let started = Instant::now();
    while written.is_ok()
        && !stopped.load(Ordering::Relaxed)
        && started.elapsed() < Duration::from_secs(60)
    {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return reader.join().ok().and_then(Result::ok).ok_or_else(|| FAILED.into());
            }
            Ok(Some(_)) => return Err(FAILED.into()),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(FAILED.into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn stopping_interrupts_a_stalled_voice() {
        let stopped = AtomicBool::new(false);
        let start = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                stopped.store(true, Ordering::Relaxed);
            });
            let mut command = Command::new("sleep");
            command.arg("10");
            assert!(run(&mut command, "test", &stopped).is_err());
        });
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
