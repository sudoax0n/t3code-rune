//! Updating with the small file a release has for the versions just before it. It holds what changed,
//! and the rest comes from the installed app. `scripts/release-patches.sh` makes it and lists it
//! with its checksum.

use std::fs;
use std::path::Path;
use std::process::Command;

use rune_update::delta::{ApplyHooks, apply_patch_reader_with};

pub(super) fn rebuild(installed: &Path, patch: &[u8], new: &Path) -> Result<(), String> {
    apply_patch_reader_with(installed, patch, new, None, None, ApplyHooks::default())?;
    // Match the package's modes even with a restrictive umask.
    run(Command::new("/bin/chmod").args(["-R", "u=rwX,go=rX"]).arg(new))
}

/// Check the staged app against the verified patch again at restart. An ad hoc signature
/// alone does not identify the publisher.
#[cfg(any(target_os = "macos", test))]
pub(super) fn intact(root: &Path, manifest: &rune_update::delta::PatchManifest) -> bool {
    use rune_update::delta::{Entry, format};
    use std::os::unix::fs::PermissionsExt;

    let mut count = 0;
    for dir in
        std::iter::once(root.to_owned()).chain(manifest.dirs.iter().map(|dir| root.join(dir)))
    {
        if !fs::symlink_metadata(&dir)
            .is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & 0o777 == 0o755)
        {
            return false;
        }
        let Ok(children) = dir.read_dir() else { return false };
        count += children.count();
    }
    if count != manifest.entries.len() + manifest.dirs.len() {
        return false;
    }
    let mut buf = [0; 64 * 1024];
    manifest.entries.iter().all(|entry| {
        let path = root.join(entry.path());
        match entry {
            Entry::Symlink { target, .. } => {
                path.read_link().is_ok_and(|link| link == Path::new(target))
            }
            Entry::Copy { size, sha256, mode, .. }
            | Entry::Patch { size, sha256, mode, .. }
            | Entry::Replace { size, sha256, mode, .. } => {
                path.symlink_metadata().is_ok_and(|meta| {
                    meta.is_file()
                        && meta.permissions().mode() & 0o7777 == format::safe_file_mode(*mode)
                }) && format::sha256_file_with_buf(&path, &mut buf)
                    .is_ok_and(|(len, hash)| len == *size && hash == *sha256)
            }
        }
    })
}

#[cfg(target_os = "linux")]
pub(super) fn deb_path(package: &fs::File) -> std::path::PathBuf {
    use std::os::fd::AsRawFd;
    format!("/proc/{}/fd/{}", std::process::id(), package.as_raw_fd()).into()
}

/// Only the open file survives the rebuild. A retry, a stale link or another download cannot
/// replace the package while the permission dialog is open.
#[cfg(target_os = "linux")]
pub(super) fn deb(
    root: &Path,
    patch: &[u8],
    path: &Path,
    version: &str,
) -> Result<fs::File, String> {
    use std::os::unix::fs::DirBuilderExt;

    let work = path.with_file_name(format!("patched-{}", t3_store::new_id()));
    fs::DirBuilder::new().mode(0o700).create(&work).map_err(|error| error.to_string())?;
    let result = build_deb(root, patch, &work, version);
    let _ = fs::remove_dir_all(&work);
    result
}

#[cfg(target_os = "linux")]
fn build_deb(root: &Path, patch: &[u8], work: &Path, version: &str) -> Result<fs::File, String> {
    let tree = work.join("tree");
    rebuild(root, patch, &tree)?;
    let package = work.join("update.deb");
    let build = ["-Zzstd", "-z1", "--root-owner-group", "--build"];
    run(Command::new("/usr/bin/dpkg-deb").args(build).arg(&tree).arg(&package))?;
    let package = fs::File::open(package).map_err(|error| error.to_string())?;
    package.sync_all().map_err(|error| error.to_string())?;
    let fields = Command::new("/usr/bin/dpkg-deb")
        .arg("--field")
        .arg(deb_path(&package))
        .args(["Package", "Version", "Architecture"])
        .output()
        .map_err(|error| error.to_string())?;
    let version = version.replacen('-', "~", 1);
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
    let expected = format!("Package: t3-code-rune\nVersion: {version}\nArchitecture: {arch}\n");
    if !fields.status.success() || fields.stdout != expected.as_bytes() {
        return Err("The patch built a different package than the release says.".into());
    }
    Ok(package)
}

fn run(command: &mut Command) -> Result<(), String> {
    let done = command.output().map_err(|error| error.to_string())?;
    let reason = || String::from_utf8_lossy(&done.stderr).trim().to_owned();
    done.status.success().then_some(()).ok_or_else(reason)
}

#[cfg(test)]
mod tests {
    use rune_update::delta::{DiffOptions, create_patch};

    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_staged_app_must_still_match_the_patch_at_restart() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let folder = std::env::temp_dir().join(format!("rune-patch-{}", t3_store::new_id()));
        let [old, new, app] = ["old", "new", "staged.app"].map(|name| folder.join(name));
        fs::create_dir_all(&old).unwrap();
        write(&new, "MacOS/program", "program");
        fs::set_permissions(new.join("MacOS/program"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("MacOS/program", new.join("link")).unwrap();
        let path = folder.join("update.patch");
        create_patch(&old, &new, &path, &DiffOptions::default()).unwrap();
        let manifest = rune_update::delta::inspect_patch(&path).unwrap();
        rebuild(&old, &fs::read(&path).unwrap(), &app).unwrap();
        assert!(intact(&app, &manifest));
        fs::set_permissions(app.join("MacOS/program"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!intact(&app, &manifest));
        fs::set_permissions(app.join("MacOS/program"), fs::Permissions::from_mode(0o755)).unwrap();
        write(&app, "extra", "extra");
        assert!(!intact(&app, &manifest));
        fs::remove_file(app.join("extra")).unwrap();
        fs::remove_file(app.join("link")).unwrap();
        symlink("../new/MacOS/program", app.join("link")).unwrap();
        assert!(!intact(&app, &manifest));
        fs::remove_file(app.join("link")).unwrap();
        symlink("MacOS/program", app.join("link")).unwrap();
        write(&app, "MacOS/program", "changed");
        assert!(!intact(&app, &manifest));
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_patched_package_is_the_released_one_and_a_changed_install_is_refused() {
        let folder = std::env::temp_dir().join(format!("rune-patch-{}", t3_store::new_id()));
        let [old, new, out] = ["old", "new", "out"].map(|name| folder.join(name));
        let program = "one program ".repeat(2000);
        for (root, version) in [(&old, "1.0.0"), (&new, "1.0.1")] {
            write(root, "usr/lib/rune/program", &format!("{program}{version}"));
            write(root, "usr/lib/rune/data", "the same in both");
        }
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
        let control = format!(
            "Package: t3-code-rune\nVersion: 1.0.1\nArchitecture: {arch}\nMaintainer: a <a@b.c>\nDescription: a\n"
        );
        write(&new, "DEBIAN/control", &control);
        fs::create_dir_all(&out).unwrap();
        let patch = out.join("update.patch");
        create_patch(&old, &new, &patch, &DiffOptions::default()).unwrap();

        let other = folder.join("other");
        fs::write(&other, "keep").unwrap();
        std::os::unix::fs::symlink(&other, out.join("update.deb")).unwrap();
        let bytes = fs::read(&patch).unwrap();
        let path = out.join("update.deb");
        let package = deb(&old, &bytes, &path, "1.0.1").unwrap();
        assert_eq!(fs::metadata(other).unwrap().len(), 4, "followed an old link");
        let unpacked = folder.join("unpacked");
        run(Command::new("dpkg-deb").arg("-R").arg(deb_path(&package)).arg(&unpacked)).unwrap();
        run(Command::new("diff").arg("-r").arg(&new).arg(&unpacked)).unwrap();

        assert!(deb(&old, &bytes, &path, "1.0.2").is_err());
        write(&old, "usr/lib/rune/program", "changed by hand");
        assert!(deb(&old, &bytes, &path, "1.0.1").is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
