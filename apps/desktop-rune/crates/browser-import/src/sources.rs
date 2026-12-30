//! The browsers Rune can import from and where each keeps its cookie store on this system. Ports the
//! parts of `Sources.ts` the client needs: which browsers exist, their per-system paths, and the
//! profiles inside each. The elaborate "is the browser running" lock probing is left out; the SQLite
//! snapshot copes with a live store.

use std::path::{Path, PathBuf};

use crate::chromium::{self, Platform};
use crate::{CookieReadResult, ImportError, keys};

// Each variant is the host on its own platform (via `HOST_OS`) and all three are exercised in tests,
// so on any single build two look unused.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Os {
    Mac,
    Windows,
    Linux,
}

#[cfg(target_os = "macos")]
const HOST_OS: Os = Os::Mac;
#[cfg(windows)]
const HOST_OS: Os = Os::Windows;
#[cfg(not(any(target_os = "macos", windows)))]
const HOST_OS: Os = Os::Linux;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Chromium,
    Firefox,
    Safari,
}

/// A browser Rune can import from, as a static definition.
struct Definition {
    id: &'static str,
    name: &'static str,
    engine: Engine,
    keychain_service: Option<&'static str>,
    keychain_account: Option<&'static str>,
    /// Segments under macOS Application Support (Chromium/Firefox) or the Safari container.
    mac: &'static [&'static str],
    /// Segments under the Linux config home, when the browser exists there.
    linux: Option<&'static [&'static str]>,
    /// Segments under Windows LocalAppData (Chromium) or AppData (Firefox), when it exists there.
    windows: Option<&'static [&'static str]>,
}

const fn chromium(
    id: &'static str,
    name: &'static str,
    keychain_service: &'static str,
    keychain_account: &'static str,
    mac: &'static [&'static str],
    linux: Option<&'static [&'static str]>,
    windows: Option<&'static [&'static str]>,
) -> Definition {
    Definition {
        id,
        name,
        engine: Engine::Chromium,
        keychain_service: Some(keychain_service),
        keychain_account: Some(keychain_account),
        mac,
        linux,
        windows,
    }
}

static DEFINITIONS: &[Definition] = &[
    chromium(
        "chrome",
        "Chrome",
        "Chrome Safe Storage",
        "Chrome",
        &["Google", "Chrome"],
        Some(&["google-chrome"]),
        None,
    ),
    chromium(
        "chromium",
        "Chromium",
        "Chromium Safe Storage",
        "Chromium",
        &["Chromium"],
        Some(&["chromium"]),
        None,
    ),
    chromium(
        "edge",
        "Microsoft Edge",
        "Microsoft Edge Safe Storage",
        "Microsoft Edge",
        &["Microsoft Edge"],
        Some(&["microsoft-edge"]),
        None,
    ),
    chromium(
        "brave",
        "Brave",
        "Brave Safe Storage",
        "Brave",
        &["BraveSoftware", "Brave-Browser"],
        Some(&["BraveSoftware", "Brave-Browser"]),
        None,
    ),
    chromium(
        "vivaldi",
        "Vivaldi",
        "Vivaldi Safe Storage",
        "Vivaldi",
        &["Vivaldi"],
        Some(&["vivaldi"]),
        None,
    ),
    chromium(
        "opera",
        "Opera",
        "Opera Safe Storage",
        "Opera",
        &["com.operasoftware.Opera"],
        Some(&["opera"]),
        None,
    ),
    chromium("arc", "Arc", "Arc Safe Storage", "Arc", &["Arc", "User Data"], None, None),
    chromium(
        "helium",
        "Helium",
        "Helium Storage Key",
        "Helium",
        &["net.imput.helium"],
        Some(&["net.imput.helium"]),
        Some(&["imput", "Helium", "User Data"]),
    ),
    Definition {
        id: "safari",
        name: "Safari",
        engine: Engine::Safari,
        keychain_service: None,
        keychain_account: None,
        mac: &[],
        linux: None,
        windows: None,
    },
    Definition {
        id: "firefox",
        name: "Firefox",
        engine: Engine::Firefox,
        keychain_service: None,
        keychain_account: None,
        mac: &["Firefox"],
        linux: None,
        windows: None,
    },
    Definition {
        id: "zen",
        name: "Zen",
        engine: Engine::Firefox,
        keychain_service: None,
        keychain_account: None,
        mac: &["zen"],
        linux: None,
        windows: None,
    },
];

/// One importable browser and the profiles found inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub profiles: Vec<SourceProfile>,
}

/// A profile inside a source browser. `directory` is what [`crate::import`] takes back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceProfile {
    pub directory: String,
    pub name: String,
}

/// Where this system keeps browser data. Built from the environment, or supplied directly in tests.
#[derive(Clone, Debug)]
pub(crate) struct PathContext {
    home: PathBuf,
    config_home: PathBuf,
    app_data: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
}

fn host_context() -> PathContext {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let home = var("HOME").or_else(|| var("USERPROFILE")).unwrap_or_default();
    let config_home = var("XDG_CONFIG_HOME")
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    PathContext { home, config_home, app_data: var("APPDATA"), local_app_data: var("LOCALAPPDATA") }
}

impl Definition {
    fn supports(&self, os: Os) -> bool {
        match self.engine {
            Engine::Safari => os == Os::Mac,
            Engine::Firefox => true,
            Engine::Chromium => match os {
                Os::Mac => true,
                Os::Linux => self.linux.is_some(),
                Os::Windows => self.windows.is_some(),
            },
        }
    }

    fn user_data_dir(&self, ctx: &PathContext, os: Os) -> Option<PathBuf> {
        match self.engine {
            Engine::Safari => (os == Os::Mac)
                .then(|| ctx.home.join("Library/Containers/com.apple.Safari/Data/Library/Cookies")),
            Engine::Firefox => Some(match os {
                Os::Mac => ctx.home.join("Library/Application Support").join(self.mac.first()?),
                Os::Windows if self.id == "firefox" => {
                    ctx.app_data.as_ref()?.join("Mozilla").join("Firefox")
                }
                Os::Windows => ctx.app_data.as_ref()?.join(self.mac.first()?),
                Os::Linux if self.id == "firefox" => ctx.home.join(".mozilla/firefox"),
                Os::Linux => ctx.config_home.join(self.mac.first()?),
            }),
            Engine::Chromium => Some(match os {
                Os::Mac => {
                    let mut path = ctx.home.join("Library/Application Support");
                    path.extend(self.mac);
                    path
                }
                Os::Windows => {
                    let mut path = ctx.local_app_data.as_ref()?.clone();
                    path.extend(self.windows?);
                    path
                }
                Os::Linux => {
                    let mut path = ctx.config_home.clone();
                    path.extend(self.linux?);
                    path
                }
            }),
        }
    }

    /// Candidate cookie files for a profile directory, most-preferred first.
    fn cookie_candidates(&self, ctx: &PathContext, os: Os, profile_dir: &str) -> Vec<PathBuf> {
        let Some(root) = self.user_data_dir(ctx, os) else { return Vec::new() };
        let profile_path = if Path::new(profile_dir).is_absolute() {
            PathBuf::from(profile_dir)
        } else {
            root.join(profile_dir)
        };
        match self.engine {
            Engine::Firefox => vec![profile_path.join("cookies.sqlite")],
            Engine::Safari => vec![profile_path.join("Cookies.binarycookies")],
            // Chromium 96+ keeps the jar under Network/; an upgrade leaves the old one behind.
            Engine::Chromium => {
                vec![profile_path.join("Network/Cookies"), profile_path.join("Cookies")]
            }
        }
    }

    fn resolve_cookie_db(&self, ctx: &PathContext, os: Os, profile_dir: &str) -> Option<PathBuf> {
        self.cookie_candidates(ctx, os, profile_dir).into_iter().find(|path| path.is_file())
    }

    fn list_profiles(&self, ctx: &PathContext, os: Os) -> Vec<SourceProfile> {
        match self.engine {
            Engine::Chromium => list_chromium_profiles(self, ctx, os),
            Engine::Firefox => list_firefox_profiles(self, ctx, os),
            Engine::Safari => list_safari_profiles(ctx, os),
        }
    }
}

/// A profile directory segment must be a single, safe name: browser metadata is user-writable.
fn is_safe_profile_directory(directory: &str) -> bool {
    !directory.is_empty()
        && directory != "."
        && directory != ".."
        && !directory.contains(['/', '\\', '\0'])
}

fn list_chromium_profiles(def: &Definition, ctx: &PathContext, os: Os) -> Vec<SourceProfile> {
    let Some(root) = def.user_data_dir(ctx, os) else { return Vec::new() };
    let mut profiles = Vec::new();

    // Local State names the profiles and their display names.
    if let Ok(text) = std::fs::read_to_string(root.join("Local State"))
        && let Ok(state) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(cache) =
            state.pointer("/profile/info_cache").and_then(serde_json::Value::as_object)
    {
        for (directory, info) in cache {
            if !is_safe_profile_directory(directory) {
                continue;
            }
            if def.resolve_cookie_db(ctx, os, directory).is_none() {
                continue;
            }
            let name = info.get("name").and_then(serde_json::Value::as_str).map(str::trim);
            let name = name.filter(|name| !name.is_empty()).unwrap_or(directory).to_owned();
            profiles.push(SourceProfile { directory: directory.clone(), name });
        }
    }
    if !profiles.is_empty() {
        return profiles;
    }

    // Nothing declared: take any subdirectory that holds a cookie jar.
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let Some(directory) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if is_safe_profile_directory(&directory)
                && def.resolve_cookie_db(ctx, os, &directory).is_some()
            {
                profiles.push(SourceProfile { directory: directory.clone(), name: directory });
            }
        }
    }
    profiles
}

fn list_firefox_profiles(def: &Definition, ctx: &PathContext, os: Os) -> Vec<SourceProfile> {
    let Some(root) = def.user_data_dir(ctx, os) else { return Vec::new() };
    let mut profiles = Vec::new();

    if let Ok(ini) = std::fs::read_to_string(root.join("profiles.ini")) {
        for profile in parse_firefox_profiles(&ini) {
            if def.resolve_cookie_db(ctx, os, &profile.directory).is_some() {
                profiles.push(profile);
            }
        }
    }
    if !profiles.is_empty() {
        return profiles;
    }

    // Declared profiles stale or absent: scan the standard profiles folder.
    let scan_root = if os == Os::Linux { root.clone() } else { root.join("Profiles") };
    if let Ok(entries) = std::fs::read_dir(&scan_root) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            let directory = if os == Os::Linux { name.clone() } else { format!("Profiles/{name}") };
            if def.resolve_cookie_db(ctx, os, &directory).is_some() {
                profiles.push(SourceProfile { directory, name });
            }
        }
    }
    profiles
}

/// Parses relative `PathN=` entries from `profiles.ini`. Only `[ProfileN]` blocks describe profiles;
/// `[Install*]` blocks only pick a default.
fn parse_firefox_profiles(ini: &str) -> Vec<SourceProfile> {
    let mut profiles = Vec::new();
    let mut in_profile = false;
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let mut is_relative = true;

    let mut flush = |name: &mut Option<String>,
                     path: &mut Option<String>,
                     is_relative: &mut bool| {
        if let Some(dir) = path.take() {
            // Only keep safe relative names; an absolute or escaping path is ignored.
            if *is_relative
                && !dir.contains(['\\', '\0'])
                && !Path::new(&dir).is_absolute()
                && !dir.contains("..")
            {
                let display = name.take().map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
                profiles
                    .push(SourceProfile { directory: dir.clone(), name: display.unwrap_or(dir) });
            }
        }
        *name = None;
        *is_relative = true;
    };

    for raw in ini.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix('[') {
            flush(&mut name, &mut path, &mut is_relative);
            // A `[ProfileN]` header, with at least one character where the number goes.
            in_profile = rest.ends_with(']')
                && rest.len() > 8
                && rest.to_ascii_lowercase().starts_with("profile");
            continue;
        }
        if !in_profile {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => name = Some(value.trim().to_owned()),
            "path" => path = Some(value.trim().to_owned()),
            "isrelative" => is_relative = value.trim() != "0",
            _ => {}
        }
    }
    flush(&mut name, &mut path, &mut is_relative);
    profiles
}

fn list_safari_profiles(ctx: &PathContext, os: Os) -> Vec<SourceProfile> {
    if os != Os::Mac {
        return Vec::new();
    }
    // The default jar sits at the Cookies root; named profiles live beside it under WebsiteDataStore.
    let mut profiles = vec![SourceProfile { directory: ".".into(), name: "Safari".into() }];
    let library = ctx.home.join("Library");
    let stores = library.join("WebKit/WebsiteDataStore");
    if let Ok(entries) = std::fs::read_dir(&stores) {
        let mut named: Vec<SourceProfile> = Vec::new();
        for entry in entries.flatten() {
            let Some(uuid) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if !is_safari_profile_uuid(&uuid) {
                continue;
            }
            let directory = stores.join(&uuid).join("Cookies");
            if directory.join("Cookies.binarycookies").is_file() {
                named.push(SourceProfile {
                    directory: directory.to_string_lossy().into_owned(),
                    name: uuid,
                });
            }
        }
        named.sort_by(|a, b| a.name.cmp(&b.name));
        profiles.extend(named);
    }
    profiles
}

fn is_safari_profile_uuid(value: &str) -> bool {
    let groups = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = value.split('-').collect();
    parts.len() == groups.len()
        && parts
            .iter()
            .zip(groups)
            .all(|(part, len)| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn definition(id: &str) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|def| def.id == id)
}

pub(crate) fn import(
    source_id: &str,
    profile_directory: &str,
) -> Result<CookieReadResult, ImportError> {
    definition(source_id).ok_or(ImportError::NotInstalled)?.import(profile_directory)
}

impl Definition {
    pub(crate) fn import(&self, profile_directory: &str) -> Result<CookieReadResult, ImportError> {
        let ctx = host_context();
        if !self.supports(HOST_OS) {
            return Err(ImportError::UnsupportedPlatform);
        }
        // The requested profile must be one we list, so no path escapes the browser's data.
        let listed = self.list_profiles(&ctx, HOST_OS);
        if !listed.iter().any(|profile| profile.directory == profile_directory) {
            return Err(ImportError::UnknownSourceProfile);
        }
        let database = self
            .resolve_cookie_db(&ctx, HOST_OS, profile_directory)
            .ok_or(ImportError::ReadFailed)?;
        match self.engine {
            Engine::Firefox => crate::firefox::read_firefox_cookies(&database),
            Engine::Safari => crate::safari::read_safari_cookies(&database)
                .map(|cookies| CookieReadResult { cookies, undecryptable: 0 }),
            Engine::Chromium => {
                let local_state =
                    self.user_data_dir(&ctx, HOST_OS).map(|root| root.join("Local State"));
                let key_material = keys::resolve_chromium_keys(
                    self.keychain_service,
                    self.keychain_account,
                    local_state.as_deref(),
                )?;
                chromium::read_chromium_cookies(&database, &key_material, host_platform())
            }
        }
    }
}

fn host_platform() -> Platform {
    match HOST_OS {
        Os::Mac => Platform::Mac,
        Os::Windows => Platform::Windows,
        Os::Linux => Platform::Linux,
    }
}

fn to_source(def: &Definition, profiles: Vec<SourceProfile>) -> Source {
    Source { id: def.id.to_owned(), name: def.name.to_owned(), profiles }
}

/// Every browser this system could import from, whether or not it is installed.
pub fn sources() -> Vec<Source> {
    DEFINITIONS
        .iter()
        .filter(|def| def.supports(HOST_OS))
        .map(|def| to_source(def, Vec::new()))
        .collect()
}

/// Only the browsers that are installed and hold at least one cookie store, with their profiles.
pub fn installed_sources() -> Vec<Source> {
    let ctx = host_context();
    DEFINITIONS
        .iter()
        .filter(|def| def.supports(HOST_OS))
        .filter_map(|def| {
            let profiles = def.list_profiles(&ctx, HOST_OS);
            let installed = profiles
                .iter()
                .any(|profile| def.resolve_cookie_db(&ctx, HOST_OS, &profile.directory).is_some());
            installed.then(|| to_source(def, profiles))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn make_cookie_db(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch("create table cookies (host_key text)").unwrap();
    }

    fn ctx_at(home: &Path) -> PathContext {
        PathContext {
            home: home.to_path_buf(),
            config_home: home.join(".config"),
            app_data: None,
            local_app_data: None,
        }
    }

    #[test]
    fn chromium_profiles_come_from_local_state() {
        let home = std::env::temp_dir().join(format!("t3code-src-chrome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let ctx = ctx_at(&home);
        let def = definition("chrome").unwrap();
        let root = def.user_data_dir(&ctx, Os::Linux).unwrap();
        write(
            &root.join("Local State"),
            r#"{"profile":{"info_cache":{"Default":{"name":"Me"},"Profile 1":{"name":"Work"},"../evil":{"name":"x"}}}}"#,
        );
        make_cookie_db(&root.join("Default/Network/Cookies"));
        make_cookie_db(&root.join("Profile 1/Cookies"));

        let mut profiles = def.list_profiles(&ctx, Os::Linux);
        profiles.sort_by(|a, b| a.directory.cmp(&b.directory));
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0], SourceProfile { directory: "Default".into(), name: "Me".into() });
        assert_eq!(
            profiles[1],
            SourceProfile { directory: "Profile 1".into(), name: "Work".into() }
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn firefox_profiles_come_from_profiles_ini() {
        let home = std::env::temp_dir().join(format!("t3code-src-ff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let ctx = ctx_at(&home);
        let def = definition("firefox").unwrap();
        let root = def.user_data_dir(&ctx, Os::Linux).unwrap();
        write(
            &root.join("profiles.ini"),
            "[Profile0]\nName=default\nIsRelative=1\nPath=abc.default\n\n[Install123]\nDefault=abc.default\n",
        );
        make_cookie_db(&root.join("abc.default/cookies.sqlite"));

        let profiles = def.list_profiles(&ctx, Os::Linux);
        assert_eq!(
            profiles,
            vec![SourceProfile { directory: "abc.default".into(), name: "default".into() }]
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn parse_firefox_profiles_skips_absolute_and_escaping_paths() {
        let ini = "[Profile0]\nPath=good.rel\nIsRelative=1\n\n[Profile1]\nPath=/abs/path\nIsRelative=0\n\n[Profile2]\nPath=../escape\nIsRelative=1\n";
        let profiles = parse_firefox_profiles(ini);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].directory, "good.rel");
    }

    #[test]
    fn user_data_dirs_follow_each_system() {
        let home = PathBuf::from("/home/me");
        let ctx = PathContext {
            home: home.clone(),
            config_home: home.join(".config"),
            app_data: Some(PathBuf::from("/app/data")),
            local_app_data: Some(PathBuf::from("/local/data")),
        };
        let chrome = definition("chrome").unwrap();
        assert_eq!(
            chrome.user_data_dir(&ctx, Os::Mac).unwrap(),
            home.join("Library/Application Support/Google/Chrome"),
        );
        assert_eq!(
            chrome.user_data_dir(&ctx, Os::Linux).unwrap(),
            home.join(".config/google-chrome"),
        );
        // Chrome ships no Windows import path, so there is no directory for it.
        assert!(chrome.user_data_dir(&ctx, Os::Windows).is_none());
        assert!(!chrome.supports(Os::Windows));

        let helium = definition("helium").unwrap();
        assert_eq!(
            helium.user_data_dir(&ctx, Os::Windows).unwrap(),
            PathBuf::from("/local/data/imput/Helium/User Data"),
        );

        for (id, directory) in [("firefox", "Mozilla/Firefox"), ("zen", "zen")] {
            let expected = PathBuf::from("/app/data").join(directory);
            assert_eq!(definition(id).unwrap().user_data_dir(&ctx, Os::Windows), Some(expected));
        }

        let safari = definition("safari").unwrap();
        assert!(safari.supports(Os::Mac));
        assert!(!safari.supports(Os::Linux));
    }

    #[test]
    fn safari_uuid_check() {
        assert!(is_safari_profile_uuid("A1B2C3D4-1234-5678-9abc-0123456789ef"));
        assert!(!is_safari_profile_uuid("DefaultProfile"));
        assert!(!is_safari_profile_uuid("../.."));
    }
}
