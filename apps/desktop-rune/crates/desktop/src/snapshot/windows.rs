//! Print just the foreground window. A desktop crop could include another app over it.
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
};

use super::Picture;

pub fn available() -> bool {
    true
}

pub fn capture(include_text: bool) -> Result<Picture, String> {
    let again = "Try the capture again.";
    let mut title = [0; 1001];
    let mut owner = 0;
    // SAFETY: the foreground handle is borrowed and both output buffers live through the calls.
    let (window, len) = unsafe {
        let window = GetForegroundWindow();
        GetWindowThreadProcessId(window, &mut owner);
        (window, GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32))
    };
    if window.is_null() || owner == 0 || owner == std::process::id() {
        return Err("The active window is not available for capture.".into());
    }
    let name = String::from_utf16_lossy(&title[..len as usize]);
    let dir = super::folder();
    super::private_folder(&dir).map_err(|_| again)?;
    let path =
        dir.join(format!("capture-{}-{}.png", std::process::id(), t3_store::Timestamp::now().0));
    let text = path.with_extension("txt");
    let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or(again)?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("../../assets/snapshot.ps1"),
        ])
        .env("T3_WINDOW", (window as isize).to_string())
        .env("T3_OWNER", owner.to_string())
        .env("T3_PNG", &path)
        .env("T3_TEXT", &text)
        .env("T3_APP_TEXT", if include_text { "1" } else { "0" })
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| again)?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(8) => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    // Unresponsive accessibility providers must not cost us the image.
    let png = std::fs::read(&path);
    let labels = if include_text { std::fs::read_to_string(&text).ok() } else { None };
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(text);
    Ok(Picture { png: png.map_err(|_| again)?, name, app_name: "Application".into(), text: labels })
}

pub fn shifts() -> (bool, bool) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
    }
    // SAFETY: VK_LSHIFT and VK_RSHIFT are virtual key codes. Only the high (currently down) bit matters.
    unsafe { (GetAsyncKeyState(0xa0) < 0, GetAsyncKeyState(0xa1) < 0) }
}
