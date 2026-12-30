//! Updating with the small file a release has for the versions just before it. It holds what changed,
//! and the rest comes from the installed app. `scripts/release-patches.sh` makes it and lists it
//! with its checksum.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rune_update::delta::{ApplyHooks, apply_patch_reader_with};

#[cfg(target_os = "macos")]
use super::bundle::Bundle;
use super::install::Kind;

/// Makes the new version beside `path`, from this one. Every file in it is checked against the
/// patch, so an installed file that someone changed is an error and the whole package is needed.
pub(super) fn apply(patch: &[u8], path: &Path, kind: Kind) -> Result<PathBuf, String> {
    match kind {
        #[cfg(target_os = "macos")]
        Kind::Mac => {
            let app = Bundle::own().ok_or("T3 Code Rune no longer runs from its app.")?.app;
            let name = app.file_name().unwrap_or_default();
            rebuild(&app, patch, &fresh(path, "patched")?.join(name))
        }
        Kind::Deb => {
            let tree = fresh(path, "patched")?;
            let made = deb(Path::new("/"), patch, &tree, path);
            let _ = fs::remove_dir_all(&tree);
            made
        }
        _ => Err("This kind of install takes whole packages only.".into()),
    }
}

fn fresh(patch: &Path, name: &str) -> Result<PathBuf, String> {
    let folder = patch.with_file_name(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    Ok(folder)
}

fn rebuild(installed: &Path, patch: &[u8], new: &Path) -> Result<PathBuf, String> {
    apply_patch_reader_with(installed, patch, new, None, None, ApplyHooks::default())?;
    Ok(new.to_owned())
}

/// The patch has the package's control files too, so `dpkg` installs this like the released one.
fn deb(root: &Path, patch: &[u8], tree: &Path, package: &Path) -> Result<PathBuf, String> {
    rebuild(root, patch, tree)?;
    // The person's umask must not end up in the system's folders.
    run(Command::new("chmod").args(["-R", "u=rwX,go=rX"]).arg(tree))?;
    // It is unpacked right away, so do not spend time on making it small.
    let build = ["-Zzstd", "-z1", "--root-owner-group", "--build"];
    run(Command::new("dpkg-deb").args(build).arg(tree).arg(package))?;
    Ok(package.to_owned())
}

fn run(command: &mut Command) -> Result<(), String> {
    let done = command.output().map_err(|error| error.to_string())?;
    let reason = || String::from_utf8_lossy(&done.stderr).trim().to_owned();
    done.status.success().then_some(()).ok_or_else(reason)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use rune_update::delta::{DiffOptions, create_patch};

    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_patched_package_is_the_released_one_and_a_changed_install_is_refused() {
        let folder = std::env::temp_dir().join(format!("rune-patch-{}", t3_store::new_id()));
        let [old, new, out] = ["old", "new", "out"].map(|name| folder.join(name));
        let program = "one program ".repeat(2000);
        for (root, version) in [(&old, "1.0.0"), (&new, "1.0.1")] {
            write(root, "usr/lib/rune/program", &format!("{program}{version}"));
            write(root, "usr/lib/rune/data", "the same in both");
        }
        let control = "Package: rune\nVersion: 1.0.1\nArchitecture: all\nMaintainer: a <a@b.c>\nDescription: a\n";
        write(&new, "DEBIAN/control", control);
        fs::create_dir_all(&out).unwrap();
        let patch = out.join("update.patch");
        create_patch(&old, &new, &patch, &DiffOptions::default()).unwrap();

        let bytes = fs::read(&patch).unwrap();
        let path = out.join("update.deb");
        let package = deb(&old, &bytes, &fresh(&patch, "tree").unwrap(), &path).unwrap();
        let unpacked = folder.join("unpacked");
        run(Command::new("dpkg-deb").arg("-R").arg(&package).arg(&unpacked)).unwrap();
        run(Command::new("diff").arg("-r").arg(&new).arg(&unpacked)).unwrap();

        write(&old, "usr/lib/rune/program", "changed by hand");
        assert!(deb(&old, &bytes, &fresh(&patch, "tree").unwrap(), &path).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
