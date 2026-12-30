//! What the person's login shell sets up, `PATH` above all. A profile can take seconds to run and
//! the server does nothing before it has, so a start uses what was read during the last one, and
//! reads it again for the next. The rules are those of `apps/server/src/os-jank.ts`.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::paths::{Home, write_private};

/// A version manager's own record of its `PATH` has to travel with that `PATH`.
const NAMES: [&str; 5] =
    ["PATH", "__MISE_DIFF", "FNM_MULTISHELL_PATH", "JAVA_HOME", "T3CODE_FEATURE_FLAGS"];
/// The server is busy starting until then.
const READ_AFTER: Duration = Duration::from_secs(10);
const READ_LIMIT: Duration = Duration::from_secs(25);
/// Everything that installers and people edit to change `PATH`.
const PROFILES: [&str; 15] = [
    ".zshenv",
    ".zprofile",
    ".zshrc",
    ".zlogin",
    ".bash_profile",
    ".bash_login",
    ".bashrc",
    ".profile",
    ".config/fish/config.fish",
    ".config/fish/conf.d",
    ".config/mise/config.toml",
    ".tool-versions",
    ".nvm/alias/default",
    "/etc/paths",
    "/etc/paths.d",
];

#[derive(Serialize, Deserialize)]
pub struct ShellEnvironment {
    shell: String,
    inputs: String,
    values: BTreeMap<String, String>,
    /// Size and time of each profile that was there.
    profiles: Vec<(PathBuf, u64, i64)>,
    /// Folders in `PATH` that a version manager may take away again.
    folders: Vec<PathBuf>,
}

fn file(home: &Home) -> PathBuf {
    home.state.join("desktop-backend").join("shell-environment.json")
}

/// Other shells want other words, so the server asks those itself.
fn own_shell() -> Option<String> {
    let shell = std::env::var("SHELL").ok()?;
    let name = Path::new(&shell).file_name()?.to_str()?;
    matches!(name, "bash" | "zsh" | "fish").then_some(shell)
}

fn profiles(user: &Path) -> Vec<(PathBuf, u64, i64)> {
    let folder = |name| std::env::var_os(name).filter(|it| !it.is_empty()).map(PathBuf::from);
    let config = folder("XDG_CONFIG_HOME").unwrap_or_else(|| user.join(".config"));
    profiles_in(user, &folder("ZDOTDIR").unwrap_or_else(|| user.to_owned()), &config)
}

fn profiles_in(user: &Path, zsh: &Path, config: &Path) -> Vec<(PathBuf, u64, i64)> {
    let mut paths = Vec::new();
    for name in PROFILES {
        let path = match name.strip_prefix(".config/") {
            Some(name) => config.join(name),
            None if name.starts_with(".z") => zsh.join(name),
            None => user.join(name),
        };
        // Editing a file in a folder of profiles does not change the folder itself.
        paths.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().map(|it| it.path()));
        paths.push(path);
    }
    paths.sort();
    let stamp = |path: PathBuf| {
        let about = std::fs::metadata(&path).ok()?;
        Some((path, about.size(), about.mtime() * 1_000_000_000 + about.mtime_nsec()))
    };
    paths.into_iter().filter_map(stamp).collect()
}

/// What the last start read, unless it may have changed since.
fn last(home: &Home, shell: &str, inputs: &str) -> Option<ShellEnvironment> {
    let saved: ShellEnvironment = serde_json::from_slice(&std::fs::read(file(home)).ok()?).ok()?;
    let is_current = shell == saved.shell
        && inputs == saved.inputs
        && saved.profiles == profiles(&std::env::home_dir()?)
        && saved.folders.iter().all(|folder| folder.is_dir());
    is_current.then_some(saved)
}

impl ShellEnvironment {
    pub fn apply(&self, command: &mut Command) {
        // The shell inherits the previous fnm folder and can prepend a new one.
        let inherited = std::env::var("FNM_MULTISHELL_PATH").ok();
        let stale = inherited.as_deref().filter(|old| {
            !old.is_empty() && self.values.get("FNM_MULTISHELL_PATH").is_some_and(|new| new != *old)
        });
        for (name, value) in &self.values {
            let own = std::env::var(name).unwrap_or_default();
            match name.as_str() {
                "PATH" => drop(command.env(name, merge(value, &own, stale))),
                "JAVA_HOME" if !own.is_empty() => {}
                _ => drop(command.env(name, value)),
            }
        }
    }
}

/// The shell's folders first, each one once.
fn merge(shell: &str, own: &str, stale: Option<&str>) -> String {
    let mut folders: Vec<&str> = Vec::new();
    for folder in shell.split(':').chain(own.split(':')) {
        if stale.is_some_and(|old| Path::new(folder).starts_with(old)) {
            continue;
        }
        if !folder.is_empty() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders.join(":")
}

/// A profile can pick tools by working directory, or extend the launching terminal's PATH.
pub fn prepare(home: &Home, server: &Command) -> Option<ShellEnvironment> {
    let shell = own_shell()?;
    let cwd = server.get_current_dir()?;
    let inherited = [
        "HOME",
        "PATH",
        "__MISE_DIFF",
        "FNM_MULTISHELL_PATH",
        "JAVA_HOME",
        "ZDOTDIR",
        "XDG_CONFIG_HOME",
        "NVM_DIR",
        "SSH_CONNECTION",
        "SSH_TTY",
    ]
    .map(std::env::var_os);
    let inputs = crate::random::sha256_hex(&serde_json::to_string(&(cwd, inherited)).ok()?);
    let (send, receive) = std::sync::mpsc::channel();
    let mut command = Command::new(&shell);
    command.current_dir(cwd);
    for (name, value) in server.get_envs() {
        // The server removes its allocator settings before starting child processes.
        if name == "GLIBC_TUNABLES" {
            continue;
        }
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let home = home.clone();
    let cwd = cwd.to_owned();
    std::thread::spawn(move || {
        let _ = send.send(last(&home, &shell, &inputs));
        std::thread::sleep(READ_AFTER);
        let Some(user) = std::env::home_dir() else { return };
        // Taken first, so a profile that changes meanwhile counts as changed.
        let profiles = profiles(&user);
        let values = read(command, READ_LIMIT);
        let Some(path) = values.get("PATH") else {
            let _ = std::fs::remove_file(file(&home));
            return;
        };
        let folders = existing_folders(path, &cwd);
        let saved = ShellEnvironment { shell, inputs, values, profiles, folders };
        let Ok(text) = serde_json::to_vec(&saved) else { return };
        if let Err(error) = write_private(&file(&home), &text) {
            eprintln!("could not keep the shell's environment: {error}");
        }
    });
    // Checking a mounted folder can hang. Let the server proceed with its own probe.
    receive.recv_timeout(Duration::from_millis(50)).ok().flatten()
}

fn existing_folders(path: &str, cwd: &Path) -> Vec<PathBuf> {
    path.split(':')
        .filter(|it| !it.is_empty())
        .map(|it| cwd.join(it))
        .filter(|it| it.is_dir())
        .collect()
}

/// Empty when the shell fails or takes too long.
fn read(mut command: Command, limit: Duration) -> BTreeMap<String, String> {
    // A trap that echoes each command would print the marks as well.
    let mut script = String::from(if command.get_program().as_encoded_bytes().ends_with(b"fish") {
        ""
    } else {
        "trap - DEBUG; "
    });
    for name in NAMES {
        // An exported value can contain any text, including newlines, but never a NUL.
        script += &format!("builtin printf '\\000{name}\\000'; /usr/bin/printenv {name} || true; ");
    }
    script += "builtin printf '\\000'";
    command.arg("-ilc").arg(script);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe. The timeout must only signal the new group.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let Ok(mut child) = command.spawn() else { return BTreeMap::new() };
    let stdout = child.stdout.take().expect("piped stdout");
    // A background job can keep the pipe open after the shell exits. Drain what the
    // shell wrote without waiting for EOF, with the same output limit as the server.
    let mut text = Vec::new();
    let start = Instant::now();
    // SAFETY: this is the read end of our own freshly created pipe.
    if unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == 0 {
        let mut limited = stdout.take(1024 * 1024 + 1);
        while start.elapsed() < limit {
            let status = child.try_wait();
            if limited
                .read_to_end(&mut text)
                .is_err_and(|error| error.kind() != std::io::ErrorKind::WouldBlock)
                || limited.limit() == 0
            {
                break;
            }
            match status {
                Ok(Some(status)) if status.success() => {
                    return values(&String::from_utf8_lossy(&text));
                }
                Ok(Some(_)) => return BTreeMap::new(),
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
    }
    // SAFETY: while unreaped, the child owns its process group.
    if matches!(child.try_wait(), Ok(None)) {
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.wait();
    }
    BTreeMap::new()
}

fn values(output: &str) -> BTreeMap<String, String> {
    let value = |name: &str| {
        let (_, rest) = output.split_once(&format!("\0{name}\0"))?;
        let (value, _) = rest.split_once('\0')?;
        let value = value.strip_suffix('\n')?;
        (!value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
    };
    NAMES.into_iter().filter_map(value).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_noisy_profile_still_gives_its_values() {
        let output = "Welcome back!\n\0PATH\0/a/bin:/b\n\0JAVA_HOME\0\0bye\n";
        let found = values(output);
        assert_eq!(found.get("PATH").map(String::as_str), Some("/a/bin:/b"));
        assert_eq!(found.len(), 1);
        assert_eq!(merge("/a/bin:/b", "/usr/bin:/b:", None), "/a/bin:/b:/usr/bin");
    }

    #[test]
    fn both_paths_lose_the_previous_fnm_folder() {
        let path = merge(
            "/fnm/new/bin:/fnm/old/bin:/bin",
            "/fnm/old:/fnm/older/bin:/usr/bin",
            Some("/fnm/old"),
        );
        assert_eq!(path, "/fnm/new/bin:/bin:/fnm/older/bin:/usr/bin");
    }

    #[test]
    fn marker_text_inside_an_export_does_not_end_it() {
        let java = "a 'quoted' __RUNE_JAVA_HOME_END__ path\nwith a newline\n";
        let output = format!("\0JAVA_HOME\0{java}\n\0");
        assert_eq!(values(&output)["JAVA_HOME"], java);
    }

    #[test]
    fn a_real_shell_is_read_and_a_stuck_one_is_ended() {
        let found = read(Command::new("/bin/bash"), Duration::from_secs(20));
        assert!(found["PATH"].contains("/bin"));
        let start = Instant::now();
        let stuck = std::env::temp_dir().join(format!("stuck-{}", crate::random::hex::<8>()));
        write_private(&stuck, b"#!/bin/sh\nsleep 30 & sleep 30\n").unwrap();
        std::fs::set_permissions(&stuck, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        assert!(read(Command::new(&stuck), Duration::from_millis(200)).is_empty());
        std::fs::remove_file(stuck).unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_background_job_cannot_hold_the_shell_reader_open() {
        let shell = std::env::temp_dir().join(format!("background-{}", crate::random::hex::<8>()));
        write_private(&shell, b"#!/bin/sh\nsleep 3 &\nexit 0\n").unwrap();
        std::fs::set_permissions(&shell, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let start = Instant::now();
        let _ = read(Command::new(&shell), Duration::from_millis(200));
        std::fs::remove_file(shell).unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_changed_launch_or_a_lost_folder_invalidates_the_cache() {
        let home =
            Home::at(std::env::temp_dir().join(format!("cache-{}", crate::random::hex::<8>())));
        let bin = home.base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = format!("{}:/bin", bin.display());
        let saved = ShellEnvironment {
            shell: "/bin/bash".into(),
            inputs: "original".into(),
            profiles: profiles(&std::env::home_dir().unwrap()),
            folders: existing_folders(&path, &home.base),
            values: BTreeMap::from([("PATH".into(), path)]),
        };
        write_private(&file(&home), &serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(last(&home, "/bin/bash", "original").is_some());
        assert!(last(&home, "/bin/bash", "different").is_none());
        assert!(last(&home, "/bin/zsh", "original").is_none());
        std::fs::remove_dir(bin).unwrap();
        assert!(last(&home, "/bin/bash", "original").is_none());
        std::fs::remove_dir_all(home.base).unwrap();
    }

    #[test]
    fn an_edited_profile_is_noticed() {
        let user = std::env::temp_dir().join(format!("user-{}", crate::random::hex::<8>()));
        let count = || profiles(&user).into_iter().filter(|it| it.0.starts_with(&user)).count();
        std::fs::create_dir_all(&user).unwrap();
        assert_eq!(count(), 0);
        std::fs::write(user.join(".zshrc"), "export PATH=/a:$PATH").unwrap();
        assert_eq!(count(), 1);
        let before = profiles(&user);
        std::fs::write(user.join(".zshrc"), "export PATH=/a/b:$PATH").unwrap();
        assert_ne!(before, profiles(&user));
        std::fs::remove_dir_all(user).unwrap();
    }

    #[test]
    fn profiles_are_found_where_the_shell_reads_them() {
        let user = std::env::temp_dir().join(format!("moved-{}", crate::random::hex::<8>()));
        let (zsh, config) = (user.join("zsh"), user.join("settings"));
        std::fs::create_dir_all(&zsh).unwrap();
        std::fs::create_dir_all(config.join("fish/conf.d")).unwrap();
        for file in [zsh.join(".zshrc"), config.join("fish/conf.d/tools.fish")] {
            std::fs::write(&file, "one").unwrap();
            let before = profiles_in(&user, &zsh, &config);
            std::fs::write(&file, "three").unwrap();
            assert_ne!(before, profiles_in(&user, &zsh, &config), "{}", file.display());
        }
        std::fs::remove_dir_all(user).unwrap();
    }
}
