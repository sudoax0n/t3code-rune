//! Copies the settings of the official T3 Code app the first time its threads are copied.
//!
//! Sign-ins, the server's identity and network access stay behind: two servers must not share them.

use std::collections::HashMap;
use std::path::Path;

use rune::Tx;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use t3_core::{App, RpcError};
use t3_prefs::server::{self, ServerSettings};
use t3_prefs::{client, t};
use t3_ui::{Toast, toast};

use crate::copy_threads::copy_new_files;
use crate::paths::{Home, write_private};
use crate::state::Backend;

type Json = Map<String, Value>;

const FILE: &str = "settings.json";
/// Marks a home that has the settings, so what is changed here later is never replaced.
pub const DONE: &str = "copied-t3-code-settings";

/// Both apps' threads can use the same worktrees. Cleanup here would delete one that is still in
/// use over there, and theirs would clear a folder both keep worktrees in.
const LEFT_OUT: [&str; 4] =
    ["storageCleanup", "worktreeCleanup", "worktreesDirectory", "previousWorktreesDirectories"];

/// The server writes these at its first start, to say that older settings were moved over. The
/// copied ones may still have to be.
const WRITTEN_AT_START: [&str; 3] =
    ["projectSettingsFolded", "providerDisplayNamesMigrated", "idleCompaction"];

/// Settings with one entry per project.
const BY_PROJECT: [&str; 4] = [
    "projectSettingsOverrides",
    "projectAgentBrowserAccessOverrides",
    "projectScriptOverrides",
    "projectAutoPullOverrides",
];

/// Settings whose entries stand on their own, so both apps' entries can be kept.
const BY_ENTRY: [&str; 7] = [
    "providerInstances",
    "projectSettingsOverrides",
    "mcpServers",
    "sourceControlHosts",
    "textGenerators",
    "usageLimitSources",
    "secretProviders",
];

/// What the names of the keys and tokens typed into settings start with. The folder also holds the
/// server's own keys, and sign-ins that stop working when two servers renew them.
const SECRETS: [&str; 12] = [
    "provider-env-",
    "provider-config-",
    "usage-limit-source-",
    "text-generator-",
    "device-host-",
    "simlock-device-host-",
    "voice-cloud-",
    "mcp-env-",
    "mcp-project-",
    "source-control-",
    "github-token-",
    "bitbucket-",
];

#[derive(Debug, PartialEq)]
pub struct CopiedSettings {
    /// The running app holds this device's settings, so they change through it.
    client: Json,
    /// Nothing was done here yet, so their settings replace the ones here.
    is_new: bool,
    /// The server's settings file as it was.
    before: Vec<u8>,
}

/// `None` when they were copied before. `projects` has the project here for each one over there.
pub fn copy(
    from: &Home,
    to: &Home,
    is_new: bool,
    projects: &HashMap<String, String>,
) -> std::io::Result<Option<CopiedSettings>> {
    if to.state.join(DONE).exists() {
        return Ok(None);
    }
    let [from, to] = [&from.state, &to.state];
    copy_new_files(&from.join("secrets"), &to.join("secrets"), |name| {
        SECRETS.iter().any(|start| name.starts_with(start))
    })?;
    copy_new_files(&from.join("themes"), &to.join("themes"), |_| true)?;
    if is_new && let Ok(shortcuts) = std::fs::read(from.join("keybindings.json")) {
        write_private(&to.join("keybindings.json"), &shortcuts)?;
        // Without theirs the server would take older shortcuts for up to date.
        let moved = std::fs::read(from.join("keybindings-migrations")).unwrap_or_default();
        write_private(&to.join("keybindings-migrations"), &moved)?;
    }

    let before = std::fs::read(to.join(FILE)).unwrap_or_else(|_| b"{}".to_vec());
    let mut own: Json = serde_json::from_slice(&before).unwrap_or_default();
    let theirs = understood(read(&from.join(FILE)), projects);
    let settings = if is_new {
        own.retain(|key, _| !WRITTEN_AT_START.contains(&key.as_str()));
        merge(own, theirs)
    } else {
        merge(theirs, own)
    };
    write_private(&to.join(FILE), &serde_json::to_vec_pretty(&settings)?)?;

    let mut client = read(&from.join("client-settings.json"));
    if let Some(Value::Object(inner)) = client.get_mut("settings") {
        client = std::mem::take(inner);
    }
    Ok(Some(CopiedSettings { client, is_new, before }))
}

fn read(path: &Path) -> Json {
    let contents = std::fs::read(path).unwrap_or_default();
    serde_json::from_slice(&contents).unwrap_or_default()
}

/// Leaves out values this version does not know: the server refuses a whole file for one of them.
fn understood(mut settings: Json, projects: &HashMap<String, String>) -> Json {
    let fits = |key: &String, value: &mut Value| {
        let alone = Json::from_iter([(key.clone(), value.clone())]);
        !LEFT_OUT.contains(&key.as_str()) && ServerSettings::deserialize(alone).is_ok()
    };
    for key in BY_PROJECT {
        let Some(Value::Object(entries)) = settings.get_mut(key) else { continue };
        *entries = std::mem::take(entries)
            .into_iter()
            .map(|(id, mut entry)| {
                if let (true, Value::Object(entry)) = (key == BY_PROJECT[0], &mut entry) {
                    entry.retain(fits);
                }
                (projects.get(&id).cloned().unwrap_or(id), entry)
            })
            .collect();
    }
    settings.retain(fits);
    settings
}

fn merge(mut settings: Json, over: Json) -> Json {
    for (key, value) in over {
        match (settings.get_mut(&key), value) {
            (Some(Value::Object(entries)), Value::Object(over))
                if BY_ENTRY.contains(&key.as_str()) =>
            {
                entries.extend(over);
            }
            (_, value) => {
                settings.insert(key, value);
            }
        }
    }
    settings
}

/// Applies what the running app holds itself. Returns the server's settings from before.
pub fn finish(app: &mut App, tx: &mut Tx, copied: CopiedSettings) -> Vec<u8> {
    client::adopt(app, tx, copied.client, copied.is_new);
    if let Some(state) = crate::local_state_dir(app) {
        // Without the mark the next copy only adds what is missing here.
        let _ = write_private(&state.join(DONE), b"");
    }
    copied.before
}

/// Asks the server to save nothing, which fails when it cannot read its settings. It would refuse
/// every later change too, so the settings from before come back.
pub fn check(app: &mut App, environment: &str) {
    if !server::is_local(environment) {
        return;
    }
    let Some(before) = app.get_mut::<Backend>().copier.settings_before.take() else { return };
    app.call(environment, "server.updateSettings", json!({"patch": {}}), move |app, tx, result| {
        let Err(RpcError::Failed(_)) = result else { return };
        let Some(state) = crate::local_state_dir(app) else { return };
        // The server follows the file.
        let restored = write_private(&state.join(FILE), &before);
        let told = Toast::error(t(app, "Could not copy the settings from T3 Code", &[]));
        toast(
            app,
            tx,
            match restored {
                Ok(()) => told,
                Err(error) => told.details(error.to_string()),
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Homes {
        dir: std::path::PathBuf,
        official: Home,
        own: Home,
    }

    impl Drop for Homes {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Homes {
        fn new(theirs: Value, own: Value) -> Self {
            let dir =
                std::env::temp_dir().join(format!("t3-settings-{}", crate::random::hex::<8>()));
            let homes = Self {
                official: Home::at(dir.join("official")),
                own: Home::at(dir.join("own")),
                dir,
            };
            write(&homes.official, FILE, &theirs.to_string());
            write(&homes.own, FILE, &own.to_string());
            homes
        }

        fn copy(&self, is_new: bool) -> Option<CopiedSettings> {
            let projects = HashMap::from([("theirs".into(), "mine".into())]);
            copy(&self.official, &self.own, is_new, &projects).unwrap()
        }

        fn settings(&self) -> Value {
            read(&self.own.state.join(FILE)).into()
        }
    }

    fn write(home: &Home, name: &str, contents: &str) {
        write_private(&home.state.join(name), contents.as_bytes()).unwrap();
    }

    #[test]
    fn a_new_home_gets_what_this_version_understands() {
        let homes = Homes::new(
            json!({
                "branchNamePrefix": "me",
                "idleCompaction": "in a later version",
                "storageCleanup": {"worktreeAfterDays": 7},
                "providerInstances": {"codex": {"driver": "codex", "enabled": false}},
                "projectSettingsOverrides": {"theirs": {
                    "defaultAutoPull": true,
                    "defaultRuntimeMode": "in a later version",
                    "worktreeCleanup": {"mode": "off"},
                }},
            }),
            json!({
                "branchNamePrefix": "mine",
                "projectSettingsFolded": true,
                "providerInstances": {
                    "codex": {"driver": "codex"},
                    "cursor": {"driver": "cursor", "enabled": true},
                },
            }),
        );
        write(&homes.official, "client-settings.json", r#"{"settings":{"wordWrap":false}}"#);
        write(&homes.official, "keybindings.json", "[1]");
        write(&homes.own, "keybindings-migrations", "done here");

        let copied = homes.copy(true).unwrap();
        assert_eq!(Value::from(copied.client), json!({"wordWrap": false}));
        assert_eq!(
            homes.settings(),
            json!({
                "branchNamePrefix": "me",
                "providerInstances": {
                    "codex": {"driver": "codex", "enabled": false},
                    "cursor": {"driver": "cursor", "enabled": true},
                },
                "projectSettingsOverrides": {"mine": {"defaultAutoPull": true}},
            })
        );
        let shortcuts = |name| std::fs::read(homes.own.state.join(name)).unwrap();
        assert_eq!(shortcuts("keybindings.json"), b"[1]");
        assert_eq!(shortcuts("keybindings-migrations"), b"");
    }

    #[test]
    fn a_used_home_keeps_its_own_choices_and_is_filled_only_once() {
        let homes = Homes::new(
            json!({"branchNamePrefix": "theirs", "defaultAutoPull": true}),
            json!({"branchNamePrefix": "mine"}),
        );
        write(&homes.official, "keybindings.json", "[1]");
        write(&homes.own, "keybindings.json", "[2]");

        assert!(homes.copy(false).is_some());
        let filled = json!({"branchNamePrefix": "mine", "defaultAutoPull": true});
        assert_eq!(homes.settings(), filled);
        assert_eq!(std::fs::read(homes.own.state.join("keybindings.json")).unwrap(), b"[2]");

        write(&homes.own, DONE, "");
        write(&homes.own, FILE, "{}");
        assert!(homes.copy(false).is_none());
        assert_eq!(homes.settings(), json!({}));
    }

    #[test]
    fn only_the_secrets_of_settings_are_copied() {
        let homes = Homes::new(json!({}), json!({}));
        for name in ["provider-env-a", "voice-cloud-xai", "server-signing-key", "provider-auth-a"] {
            write(&homes.official, &format!("secrets/{name}.bin"), "theirs");
        }
        write(&homes.own, "secrets/voice-cloud-xai.bin", "mine");

        homes.copy(true);
        let secret =
            |name| std::fs::read_to_string(homes.own.state.join("secrets").join(name)).ok();
        assert_eq!(secret("provider-env-a.bin").as_deref(), Some("theirs"));
        assert_eq!(secret("voice-cloud-xai.bin").as_deref(), Some("mine"));
        assert_eq!(secret("server-signing-key.bin"), None);
        assert_eq!(secret("provider-auth-a.bin"), None);
    }
}
