//! The terminal launcher installed from Settings. A launch with "app" uses Rune's own
//! single-instance handoff. Other commands run the same CLI the desktop bundles.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rune::Tx;
use t3_core::App;

const FLAG: &str = "--rune-cli";

pub fn run() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if !args.first().is_some_and(|arg| arg == FLAG) {
        return;
    }
    if args.get(1).is_some_and(|arg| arg == "app") {
        if env::var_os("SSH_CONNECTION").is_some() || env::var_os("SSH_TTY").is_some() {
            eprintln!("t3 app only controls a desktop app on the same computer.");
            std::process::exit(2);
        }
        match folder(&args, env::current_dir().ok()) {
            Some(path) if path.is_dir() => {
                #[cfg(target_os = "macos")]
                if let Some(bundle) = env::current_exe().ok().and_then(|exe| {
                    exe.ancestors()
                        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
                        .map(Path::to_owned)
                }) {
                    let opened = std::process::Command::new("/usr/bin/open")
                        .arg("-a")
                        .arg(bundle)
                        .arg(path)
                        .status();
                    std::process::exit(if opened.is_ok_and(|status| status.success()) {
                        0
                    } else {
                        1
                    });
                }
                return;
            }
            _ => {
                eprintln!("Usage: t3 app [folder]. Choose an existing folder on this computer.");
                std::process::exit(2);
            }
        }
    }
    match t3_backend::run_cli(&args[1..]) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

fn folder(args: &[OsString], cwd: Option<PathBuf>) -> Option<PathBuf> {
    let [flag, command, rest @ ..] = args else { return None };
    if flag != FLAG || command != "app" {
        return None;
    }
    match rest {
        [] => cwd,
        [path] if Path::new(path).is_absolute() => Some(path.into()),
        [path] if !path.is_empty() => Some(cwd?.join(path)),
        _ => None,
    }
}

pub fn open(app: &mut App, args: &[OsString], cwd: Option<PathBuf>, tx: &mut Tx) {
    if let Some(path) = folder(args, cwd) {
        #[cfg(windows)]
        let Ok(path) = std::path::absolute(path) else { return };
        #[cfg(not(windows))]
        let Ok(path) = path.canonicalize() else { return };
        super::folder::open(app, &[path], tx);
    }
}

#[derive(PartialEq)]
pub struct Launcher {
    pub name: &'static str,
    pub path: PathBuf,
    pub installed: bool,
    pub on_path: bool,
    script: String,
}

pub fn launcher() -> io::Result<Launcher> {
    let home = env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
    if cfg!(target_os = "macos") {
        // Finder may launch us without the terminal's usual search path.
        paths.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
    }
    let exe = t3_desktop::launcher_path()?;
    let exe = exe.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let script = if cfg!(windows) {
        let exe = exe.replace('%', "%%");
        format!("@echo off\r\n@rem T3 Code Rune\r\n\"{exe}\" {FLAG} %*\r\n")
    } else {
        let exe = exe.replace('\'', "'\\''");
        format!("#!/bin/sh\n# T3 Code Rune\nexec '{exe}' {FLAG} \"$@\"\n")
    };
    choose(&home, &paths, script)
}

fn choose(home: &Path, paths: &[PathBuf], script: String) -> io::Result<Launcher> {
    if !home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The home directory must be an absolute path.",
        ));
    }
    let local = home.join(".local/bin");
    let bin = home.join("bin");
    let mut available = None;
    for name in ["t3", "t3-rune"] {
        let file = if cfg!(windows) { format!("{name}.cmd") } else { name.to_owned() };
        let mut taken = false;
        for dir in [&local, &bin].into_iter().chain(paths) {
            let path = dir.join(&file);
            if path.symlink_metadata().is_ok() {
                if (dir == &local || dir == &bin) && owns(&path, &script) {
                    return Ok(Launcher {
                        name,
                        path,
                        installed: true,
                        on_path: paths.contains(dir),
                        script,
                    });
                }
                taken = true;
            }
            if cfg!(windows)
                && ["exe", "com", "bat", "ps1"].iter().any(|ext| path.with_extension(ext).exists())
            {
                taken = true;
            }
        }
        if !taken && available.is_none() {
            let dir = if paths.contains(&bin) && !paths.contains(&local) { &bin } else { &local };
            available = Some((name, dir.join(file), paths.contains(dir)));
        }
    }
    let (name, path, on_path) = available.ok_or_else(|| {
        io::Error::new(io::ErrorKind::AlreadyExists, "Both t3 and t3-rune are already in use.")
    })?;
    Ok(Launcher { name, path, installed: false, on_path, script })
}

fn owns(path: &Path, script: &str) -> bool {
    path.symlink_metadata().is_ok_and(|info| info.is_file() && info.len() == script.len() as u64)
        && fs::read_to_string(path).is_ok_and(|text| text == script)
}

impl Launcher {
    pub fn change(&self) -> io::Result<()> {
        self.apply_if_current(&launcher()?)
    }

    fn apply_if_current(&self, current: &Self) -> io::Result<()> {
        // Settings may have stayed open while another command was installed elsewhere on PATH.
        if self != current {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The command changed. Check the updated installation details and try again.",
            ));
        }
        if self.installed {
            if !owns(&self.path, &self.script) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            return fs::remove_file(&self.path);
        }
        fs::create_dir_all(self.path.parent().unwrap())?;
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o755);
        }
        let mut file = options.write(true).create_new(true).open(&self.path)?;
        file.write_all(self.script.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_launch_resolves_paths_from_the_terminal() {
        let cwd = env::temp_dir().join("my project");
        let mut args = vec![OsString::from(FLAG), OsString::from("app")];
        assert_eq!(folder(&args, Some(cwd.clone())), Some(cwd.clone()));
        args.push("one folder".into());
        assert_eq!(folder(&args, Some(cwd.clone())), Some(cwd.join("one folder")));
        assert_eq!(folder(&args, None), None);
        args.remove(0);
        assert_eq!(folder(&args, Some(cwd)), None);
    }

    #[test]
    fn an_existing_command_and_a_replaced_launcher_are_left_alone() {
        let home = env::temp_dir().join(format!("rune-launcher-{}", t3_store::new_id()));
        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let paths = [bin.clone()];
        let command = bin.join(if cfg!(windows) { "t3.exe" } else { "t3" });
        fs::write(&command, "other app").unwrap();
        let inspect = || choose(&home, &paths, "our launcher".into()).unwrap();
        let install = inspect();
        assert_eq!(install.name, "t3-rune");
        install.apply_if_current(&inspect()).unwrap();
        assert!(install.apply_if_current(&inspect()).is_err());
        let remove = inspect();
        assert!(remove.installed);
        remove.apply_if_current(&inspect()).unwrap();
        assert!(!remove.path.exists());
        fs::write(&remove.path, "replacement").unwrap();
        assert!(remove.apply_if_current(&remove).is_err());
        assert_eq!(fs::read_to_string(&command).unwrap(), "other app");
        assert_eq!(fs::read_to_string(&remove.path).unwrap(), "replacement");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn install_rechecks_the_command_seen_in_settings() {
        let home = env::temp_dir().join(format!("rune-command-{}", t3_store::new_id()));
        let other = home.join("other-bin");
        fs::create_dir_all(&other).unwrap();
        let paths = [home.join(".local/bin"), other.clone()];
        let inspect = || choose(&home, &paths, "launcher".into()).unwrap();
        let offered = inspect();
        assert_eq!(offered.name, "t3");
        let existing = other.join(if cfg!(windows) { "t3.exe" } else { "t3" });
        fs::write(&existing, "other app").unwrap();
        assert!(offered.apply_if_current(&inspect()).is_err());
        assert!(!offered.path.exists());
        assert_eq!(inspect().name, "t3-rune");
        assert_eq!(fs::read_to_string(&existing).unwrap(), "other app");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_relative_home_cannot_install_into_the_working_directory() {
        assert!(choose(Path::new("relative"), &[], "launcher".into()).is_err());
    }
}
