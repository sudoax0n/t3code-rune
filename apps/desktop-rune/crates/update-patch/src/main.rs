//! Run while releasing: `t3-update-patch OLD NEW FILE` writes what turns the folder OLD into NEW, for
//! apps that update from that version. The app applies it in `crates/desktop/src/updates/patch.rs`.

use std::path::Path;

use rune_update::delta::{DiffOptions, create_patch};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [old, new, file] = args.as_slice() else {
        return Err("usage: t3-update-patch OLD NEW FILE".into());
    };
    let (old, new, file) = (Path::new(old), Path::new(new), Path::new(file));
    let made = create_patch(old, new, file, &DiffOptions::default())?;
    println!(
        "{}: {} bytes, {} files changed",
        file.display(),
        made.patch_file_bytes,
        made.patched_files + made.replaced_files
    );
    Ok(())
}
