//! Puts a downloaded update in place, for the kinds of install that can take one.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rune_update::feed::electron_yaml::{ElectronFileEntry, decode_base64_sha512};
use rune_update::feed::resolve_asset_url;
use rune_update::model::Checksum;
use rune_update::transport::copy_verified;

#[cfg(target_os = "macos")]
use super::bundle::Bundle;
use super::feed::{self, Release};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::patch;

/// How this copy was installed. Only a package that can replace itself does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    AppImage,
    Deb,
    Windows,
    Mac,
    Manual,
}

impl Kind {
    pub fn find() -> Self {
        if cfg!(target_os = "linux") && app_image().is_some() {
            return Self::AppImage;
        }
        let marker = feed::resources().map(|dir| dir.join("package-type"));
        let package = marker.and_then(|path| fs::read_to_string(path).ok()).unwrap_or_default();
        match package.trim() {
            "deb" if cfg!(target_os = "linux") => Self::Deb,
            "nsis" if cfg!(windows) => Self::Windows,
            "mac" if cfg!(target_os = "macos") => Self::Mac,
            _ => Self::Manual,
        }
    }

    pub fn extension(self) -> Option<&'static str> {
        match self {
            Self::AppImage => Some(".appimage"),
            Self::Deb => Some(".deb"),
            Self::Windows => Some(".exe"),
            Self::Mac => Some(".zip"),
            Self::Manual => None,
        }
    }
}

/// The AppImage this process runs from. Programs started by an AppImage inherit its variables, so
/// this app has to be inside the mounted folder too.
pub(crate) fn app_image() -> Option<PathBuf> {
    let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
    let mounted = PathBuf::from(std::env::var_os("APPDIR")?).canonicalize().ok()?;
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    (exe.starts_with(mounted) && image.is_file()).then_some(image)
}

#[derive(Clone, Debug)]
pub(super) struct Download {
    pub version: String,
    payload: Payload,
}

#[derive(Clone, Debug)]
enum Payload {
    File(PathBuf, u64, Checksum),
    #[cfg(target_os = "macos")]
    Bundle(PathBuf, std::sync::Arc<rune_update::delta::PatchManifest>),
    #[cfg(target_os = "linux")]
    Deb(std::sync::Arc<File>, u64, Checksum),
}

impl Download {
    fn path(&self) -> PathBuf {
        match &self.payload {
            Payload::File(path, ..) => path.clone(),
            #[cfg(target_os = "macos")]
            Payload::Bundle(path, _) => path.clone(),
            #[cfg(target_os = "linux")]
            Payload::Deb(file, ..) => patch::deb_path(file),
        }
    }

    /// The file can be deleted or changed between the download and the press on Restart.
    pub fn is_intact(&self) -> bool {
        let (size, checksum) = match &self.payload {
            Payload::File(path, size, sum) => {
                if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                    return false;
                }
                (*size, *sum)
            }
            #[cfg(target_os = "macos")]
            Payload::Bundle(path, manifest) => return patch::intact(path, manifest),
            #[cfg(target_os = "linux")]
            Payload::Deb(_, size, sum) => (*size, *sum),
        };
        let Ok(file) = File::open(self.path()) else { return false };
        copy_verified(file, &mut io::sink(), size, checksum, |_, _| {}).is_ok()
    }
}

/// An AppImage is staged beside the one it replaces, since a rename only works on one disk.
fn staging(kind: Kind) -> Result<PathBuf, String> {
    if kind == Kind::AppImage {
        let image = app_image().ok_or("T3 Code Rune no longer runs from its AppImage.")?;
        let name = image.file_name().unwrap_or_default().to_string_lossy();
        return Ok(image.with_file_name(format!(".{name}.next")));
    }
    #[cfg(target_os = "macos")]
    if kind == Kind::Mac {
        return Bundle::own().ok_or("T3 Code Rune no longer runs from its app.")?.staging();
    }
    let dir = t3_prefs::state_dir().join("rune-updates");
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(dir.join(format!("update{}", kind.extension().unwrap_or_default())))
}

/// Downloads what changed since `current`, or the whole package when that does not work out.
/// Nothing is left behind unless every byte matched the manifest.
pub(super) fn download(
    release: &Release,
    kind: Kind,
    current: &str,
    mut progress: impl FnMut(u64, u64),
) -> Result<Download, String> {
    if let Some(file) = release.patch(kind, current) {
        match patched(release, &file, kind, &mut progress) {
            Ok(download) => return Ok(download),
            Err(error) => eprintln!("downloading the whole update, as its patch failed: {error}"),
        }
    }
    let file = release.file(kind).ok_or("The release has no file for this computer.")?;
    let path = staging(kind)?;
    let (size, checksum, body) = fetch(release, file)?;
    let saved = save(body, &path, size, checksum, progress).and_then(|()| check(&path, kind));
    if let Err(error) = saved {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(Download {
        version: release.manifest.version.clone(),
        payload: Payload::File(path, size, checksum),
    })
}

fn patched(
    release: &Release,
    file: &ElectronFileEntry,
    kind: Kind,
    progress: impl FnMut(u64, u64),
) -> Result<Download, String> {
    // Apply exactly the bytes we verified, without reopening a replaceable file.
    if file.size.is_none_or(|size| size > 64 * 1024 * 1024) {
        return Err("The patch is too large.".into());
    }
    let (size, checksum, body) = fetch(release, file)?;
    let mut bytes = Vec::with_capacity(size as usize);
    copy_verified(body, &mut bytes, size, checksum, progress).map_err(|error| error.to_string())?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let version = release.manifest.version.clone();
    match kind {
        #[cfg(target_os = "macos")]
        Kind::Mac => {
            let bundle = Bundle::own().ok_or("T3 Code Rune no longer runs from its app.")?;
            let path = bundle.staging()?.with_file_name("patched.app");
            patch::rebuild(&bundle.app, &bytes, &path)?;
            bundle.verify(&path, &version)?;
            let manifest = rune_update::delta::format::read_header(&mut bytes.as_slice())?;
            Ok(Download { version, payload: Payload::Bundle(path, manifest.into()) })
        }
        #[cfg(target_os = "linux")]
        Kind::Deb => {
            let package = patch::deb(Path::new("/"), &bytes, &staging(kind)?, &version)?;
            let path = patch::deb_path(&package);
            let (size, sum) = rune_update::delta::format::sha256_file(&path)?;
            let checksum = Checksum::from_hex_sha256(&sum).map_err(|error| error.to_string())?;
            Ok(Download { version, payload: Payload::Deb(package.into(), size, checksum) })
        }
        _ => Err("This kind of install takes whole packages only.".into()),
    }
}

fn fetch(
    release: &Release,
    file: &ElectronFileEntry,
) -> Result<(u64, Checksum, impl Read + use<>), String> {
    let size = file.size.ok_or("The release does not say how large its file is.")?;
    let checksum = decode_base64_sha512(&file.sha512).map_err(|error| error.to_string())?;
    let url = resolve_asset_url(&release.url, &file.url, true).map_err(|e| e.to_string())?;
    let body = feed::get(&url, Duration::from_secs(60 * 60))?;
    Ok((size, checksum, body))
}

fn save(
    body: impl Read,
    path: &Path,
    size: u64,
    checksum: Checksum,
    progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    // A link left at this path must not send the download somewhere else.
    let _ = fs::remove_file(path);
    let text = |error: io::Error| error.to_string();
    let mut file = File::options().write(true).create_new(true).open(path).map_err(text)?;
    copy_verified(body, &mut file, size, checksum, progress).map_err(|error| error.to_string())?;
    file.flush().and_then(|()| file.sync_all()).map_err(text)
}

#[cfg(target_os = "linux")]
fn check(path: &Path, kind: Kind) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if kind != Kind::AppImage {
        return Ok(());
    }
    rune_update::linux::appimage::validate_appimage_header(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|error| error.to_string())
}

#[cfg(not(target_os = "linux"))]
fn check(_: &Path, _: Kind) -> Result<(), String> {
    Ok(())
}

pub(super) enum Next {
    Relaunch,
    /// The installer starts the new version itself.
    Quit,
}

/// Runs off the UI thread: a deb asks for a password first.
pub(super) fn install(download: &Download, kind: Kind) -> Result<Next, String> {
    let path = &download.path();
    match kind {
        Kind::AppImage => {
            let image = app_image().ok_or("T3 Code Rune no longer runs from its AppImage.")?;
            fs::rename(path, image).map_err(|error| error.to_string())?;
            Ok(Next::Relaunch)
        }
        Kind::Deb => {
            let done = Command::new("pkexec").args(["dpkg", "-i"]).arg(path).output();
            let done = done.map_err(|error| format!("Could not ask for permission: {error}"))?;
            if !done.status.success() {
                let reason = String::from_utf8_lossy(&done.stderr);
                return Err(reason.lines().last().unwrap_or("The install was cancelled.").into());
            }
            if matches!(download.payload, Payload::File(..)) {
                let _ = fs::remove_file(path);
            }
            Ok(Next::Relaunch)
        }
        Kind::Windows => {
            let run = Command::new(path).args(["--force-run", "--updated"]).spawn();
            run.map(|_| Next::Quit).map_err(|error| error.to_string())
        }
        #[cfg(target_os = "macos")]
        Kind::Mac => {
            let bundle = Bundle::own().ok_or("T3 Code Rune no longer runs from its app.")?;
            bundle
                .install(path, &download.version, matches!(download.payload, Payload::Bundle(..)))
                .map(|()| Next::Relaunch)
        }
        #[cfg(not(target_os = "macos"))]
        Kind::Mac => Err("This copy can\u{2019}t install updates.".into()),
        Kind::Manual => Err("This copy can\u{2019}t install updates.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::feed::Source;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    const FILE: &str = "a new version";
    const SHA512: &str =
        "78xSwAGBIa/ZythBv0r4OLewd103ZRv8CoMljuNMXTsbbiw6tqdrq59XCv013ehTIvJRt1O7Ju6edxTjcgfyow==";

    const ARCH: &str = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };

    /// Answers each path on this computer, and returns the address.
    fn serve(answer: impl Fn(&str) -> String + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let first = lines.next().unwrap().unwrap();
                let _ = lines.map_while(Result::ok).find(String::is_empty);
                let body = answer(first.split(' ').nth(1).unwrap());
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all((head + &body).as_bytes()).unwrap();
            }
        });
        url
    }

    fn manifest(version: &str, files: &[String]) -> String {
        let size = FILE.len();
        let entry = |url| format!("  - url: {url}\n    sha512: {SHA512}\n    size: {size}\n");
        let files: String = files.iter().map(entry).collect();
        format!("version: {version}\nfiles:\n{files}")
    }

    fn newest(url: &str) -> Release {
        Source::parse(&format!("provider: generic\nurl: {url}")).unwrap().newest().unwrap()
    }

    #[test]
    fn a_patch_is_for_one_installed_version_of_the_same_release() {
        let release = |listed: &'static str, target: &'static str| {
            newest(&serve(move |path| {
                let patch = |from| format!("app-{ARCH}.from-{from}.patch");
                match path.ends_with("-patches.yml") {
                    true => manifest(listed, &[patch("8.0.0"), patch("8.0.1")])
                        .replace("files:", &format!("sha512: {target}\nfiles:")),
                    false => manifest("9.0.0", &[format!("app-{ARCH}.deb")]),
                }
            }))
        };
        let repacked = release("9.0.0", "another-checksum");
        assert!(repacked.patch(Kind::Deb, "8.0.1").is_none());
        let patch = |listed, kind, current| Some(release(listed, SHA512).patch(kind, current)?.url);
        let found = patch("9.0.0", Kind::Deb, "8.0.1");
        assert_eq!(found, Some(format!("app-{ARCH}.from-8.0.1.patch")));
        assert_eq!(patch("9.0.0", Kind::Deb, "7.0.0"), None);
        assert_eq!(patch("9.0.0", Kind::Mac, "8.0.1"), None);
        assert_eq!(patch("9.0.1", Kind::Deb, "8.0.1"), None);
    }

    #[test]
    fn only_the_file_the_manifest_names_is_kept() {
        let get = |file: &'static str| {
            let release = newest(&serve(move |path| {
                if path.ends_with("-patches.yml") {
                    manifest("9.0.0", &[format!("app-{ARCH}.from-8.0.0.patch")])
                        .replace("files:", &format!("sha512: {SHA512}\nfiles:"))
                } else if path.ends_with(".yml") {
                    manifest("9.0.0", &[format!("app-{ARCH}.deb")])
                } else if path.ends_with(".patch") {
                    // Correct checksum, invalid patch. The full package must follow.
                    FILE.to_owned()
                } else {
                    file.to_owned()
                }
            }));
            let mut transfers = 0;
            let result = download(&release, Kind::Deb, "8.0.0", |done, size| {
                if done == size {
                    transfers += 1;
                }
            });
            if file == FILE {
                assert_eq!(transfers, 2);
            }
            result
        };
        let good = get(FILE).unwrap();
        assert!(good.is_intact());
        fs::write(good.path(), "A new version").unwrap();
        assert!(!good.is_intact());

        fs::remove_file(good.path()).unwrap();
        fs::create_dir(good.path()).unwrap();
        let intact = good.is_intact();
        fs::remove_dir(good.path()).unwrap();
        assert!(!intact, "a directory cannot replace a verified package");

        assert!(get("a bad version").is_err());
        assert!(!good.path().exists());
    }
}
