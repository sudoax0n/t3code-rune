// Keep the eleven translation catalogs small in the executable. They share their keys, so those are
// stored once and each language is the list of its texts in that order. Only a non-English session
// reads any of them, on the language loader thread.
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::value::RawValue;

fn main() -> Result<(), Box<dyn Error>> {
    let source = "../../../web/src/i18n/translations";
    println!("cargo:rerun-if-changed={source}");
    let mut catalogs = BTreeMap::<String, BTreeMap<String, Box<RawValue>>>::new();
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let language = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            catalogs.insert(language, serde_json::from_str(&fs::read_to_string(path)?)?);
        }
    }
    let keys: BTreeSet<&String> = catalogs.values().flat_map(BTreeMap::keys).collect();
    pack("keys", &keys)?;
    for (language, texts) in &catalogs {
        let texts: Vec<_> = keys.iter().map(|key| texts.get(*key)).collect();
        pack(language, &texts)?;
    }
    Ok(())
}

fn pack(name: &str, list: &impl Serialize) -> Result<(), Box<dyn Error>> {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let packed = zstd::bulk::compress(&serde_json::to_vec(list)?, 22)?;
    Ok(fs::write(out.join(format!("{name}.zst")), packed)?)
}
