//! File references for other applications. A paste can happen well after the copy.
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune::{ClipboardContent, Tx};
use t3_core::App;
use t3_prefs::t;
use t3_ui::{Toast, toast};

const KEY: &str = "copy-file";
const KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// Run on a worker. Failed transfers must leave neither a partial file nor an empty directory.
pub fn stage(
    name: &str,
    write: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    stage_in(&t3_prefs::state_dir().join("file-copies"), name, write)
}

fn stage_in(
    folder: &Path,
    name: &str,
    write: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    clean(folder);
    let dir = folder.join(&*t3_store::new_id());
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    let path = dir.join(rune::drag_out::promise::sanitize_promise_name(name));
    write(&path).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(dir);
    })?;
    Ok(path)
}

pub(crate) fn clean(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|age| age > KEPT) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct FileCopy(u64);

impl FileCopy {
    pub fn begin(app: &mut App, tx: &mut Tx) -> Self {
        let copy = Self(app.try_get::<Self>().map_or(1, |old| old.0 + 1));
        app.insert(copy);
        toast(app, tx, Toast::loading(t!(app, "Copying file…")).key(KEY));
        copy
    }

    pub fn finish(self, app: &mut App, tx: &mut Tx, result: Result<PathBuf, String>) {
        // A slow download must not replace a file copied more recently.
        if app.try_get::<Self>() != Some(&self) {
            return;
        }
        let path = match result {
            Ok(path) => path,
            Err(reason) => return failed(app, tx, reason),
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let content = ClipboardContent::default().with_files([path]);
        tx.copy_rich_then(content, move |app: &mut App, result, tx: &mut Tx| {
            if app.try_get::<Self>() != Some(&self) {
                return;
            }
            match result {
                Ok(()) => toast(
                    app,
                    tx,
                    Toast::success(t!(app, "File copied")).key(KEY).description(name),
                ),
                Err(error) => failed(app, tx, error.to_string()),
            }
        });
    }
}

fn failed(app: &mut App, tx: &mut Tx, reason: String) {
    toast(app, tx, Toast::error(t!(app, "Could not copy file")).key(KEY).description(reason));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_earlier_download_cannot_overwrite_the_later_copy() {
        let mut app = App::default();
        let mut tx = Tx::default();
        app.insert(FileCopy(2));
        FileCopy(1).finish(&mut app, &mut tx, Ok("old.txt".into()));
        assert!(!tx.has_pending_copy());
        FileCopy(2).finish(&mut app, &mut tx, Ok("new.txt".into()));
        assert!(tx.has_pending_copy());
    }

    #[test]
    fn downloaded_names_stay_in_their_own_directory() {
        let root = std::env::temp_dir().join(&*t3_store::new_id());
        for (name, expected) in [
            ("../report.pdf", "report.pdf"),
            (r"C:\notes.txt", "notes.txt"),
            ("image.png", "image.png"),
            ("..", "file"),
            ("C:secret", "C_secret"),
            ("CON.txt", "_CON.txt"),
            ("", "file"),
        ] {
            let path = stage_in(&root, name, |path| std::fs::write(path, b"test")).unwrap();
            assert_eq!(path.file_name().unwrap(), expected);
            assert_eq!(path.parent().unwrap().parent(), Some(root.as_path()));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_copy_removes_its_partial_file_and_directory() {
        let root = std::env::temp_dir().join(&*t3_store::new_id());
        let failed = stage_in(&root, "partial", |path| {
            std::fs::write(path, b"partial")?;
            Err(std::io::ErrorKind::Interrupted.into())
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn expired_copies_are_removed_but_recent_ones_survive() {
        let root = std::env::temp_dir().join(&*t3_store::new_id());
        let old = root.join("old");
        let new = root.join("new");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir(&new).unwrap();
        std::fs::write(old.join("copy"), "old").unwrap();
        {
            let dir = std::fs::File::open(&old).unwrap();
            dir.set_modified(std::time::SystemTime::now() - KEPT - Duration::from_secs(5)).unwrap();
            clean(&root);
            assert!(!old.exists());
            assert!(new.exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
