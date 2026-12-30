//! This app: its version and updates, the phone apps, and the legal pages.

use rune::{Cx, El, row, text};
use t3_core::intent::Navigate;
use t3_core::{App, Route};
use t3_desktop::{self as desktop, UpdateStatus, Updates};
use t3_prefs::{server, t, t_in};
use t3_ui::{
    Button, ButtonKind, ButtonSize, Icon, SettingsRow, Toast, copy_button, font, open_link, toast,
};

use super::{page, telemetry_view};
use crate::rows::{named, section};

pub const PRIVACY_POLICY: &str = "https://t3.codes/privacy-policy";
const IOS: &str = "https://apps.apple.com/us/app/t3-code-remote-claude-more/id6787819824";
const ANDROID: &str = "https://play.google.com/store/apps/details?id=com.t3tools.t3code";

pub fn register(app: &mut App) {
    app.insert(Cli::default());
    // A press on the version row's button says when a check fails; background checks stay quiet.
    app.on::<desktop::UpdateChanged>(|app, tx, _| {
        let Some(updates) = app.try_get::<Updates>() else { return };
        if !app.shows(&Route::Settings("about")) || updates.status != UpdateStatus::Failed {
            return;
        }
        let failed = Toast::error(t(app, "Could not check for updates", &[])).key("update-check");
        let failed = match &updates.message {
            Some(reason) => failed.description(reason),
            None => failed,
        };
        toast(app, tx, failed);
    });
}

pub fn view(app: &App, _cx: &mut Cx<App>) -> El {
    page([section(app, "App", this_app(app)), section(app, "Legal", legal(app))])
}

fn button(key: &str, label: String) -> Button {
    Button::new(label).key(key).kind(ButtonKind::Outline).size(ButtonSize::Sm)
}

fn this_app(app: &App) -> Vec<El> {
    let mut rows: Vec<El> = organization(app).into_iter().collect();
    if let Some(updates) = app.try_get::<Updates>() {
        rows.push(version(app, updates));
    }
    rows.push(cli_row(app));
    let phones = row()
        .gap(8.0)
        .child(
            button("ios-app", t(app, "iPhone and iPad", &[]))
                .on_press(|app, tx| open_link(app, tx, IOS))
                .build(app),
        )
        .child(
            button("android-app", "Android".into())
                .on_press(|app, tx| open_link(app, tx, ANDROID))
                .build(app),
        );
    rows.push(
        named(app, "mobile-app")
            .description(t(app, "Connect to your server from your phone or tablet.", &[]))
            .control(phones)
            .build(app),
    );
    if server::primary_environment(app).is_some() {
        let open = button("welcome-open", t_in(app, "verb, opens a page", "Open", &[]))
            .on_press(|app, tx| app.emit(tx, Navigate(Route::Page("welcome"))));
        rows.push(
            named(app, "welcome-page")
                .description(t(
                    app,
                    "See your agents, import projects, and set up your phone.",
                    &[],
                ))
                .control(open.build(app))
                .build(app),
        );
    }
    rows
}

fn organization(app: &App) -> Option<El> {
    let policy = server::config(app, &server::primary_environment(app)?)?.get("managedPolicy")?;
    let organization = policy["organization"].as_str()?;
    let about = "This environment is managed by {organization}. Some settings and features follow its policy.";
    let row = SettingsRow::new("organization", t(app, "Organization", &[])).description(t(
        app,
        about,
        &[("organization", organization.into())],
    ));
    let row = match policy["supportUrl"].as_str().map(str::to_owned) {
        Some(url) => row.control(
            button("organization-help", t(app, "Get help", &[]))
                .on_press(move |app, tx| open_link(app, tx, &url))
                .build(app),
        ),
        None => row,
    };
    Some(row.build(app))
}

fn version(app: &App, updates: &Updates) -> El {
    use UpdateStatus::*;
    let say = |source: &str| t(app, source, &[]);
    let (label, press): (String, Option<t3_core::Command>) = match updates.status {
        Available | Manual => (say("View update"), Some(desktop::review_update)),
        Ready => (say("Restart to update"), Some(desktop::review_update)),
        Checking => (say("Checking…"), None),
        Downloading => (say("Downloading…"), None),
        Installing => (say("Installing…"), None),
        UpToDate => (say("Up to Date"), Some(desktop::check_for_updates)),
        Idle | Failed => (say("Check for Updates"), Some(desktop::check_for_updates)),
        Off => (say("Check for Updates"), None),
    };
    let control =
        button("update-check", label).disabled(press.is_none()).on_press(move |app, tx| {
            if let Some(press) = press {
                press(app, tx);
            }
        });
    let description = match (updates.status, &updates.version, &updates.message) {
        (Manual, Some(version), _) => {
            let found =
                t(app, "Update {version} available", &[("version", version.as_str().into())]);
            let how = say(updates.how_to_update());
            format!("{found}. {how}")
        }
        (Available | Ready, _, Some(problem)) => say(problem),
        (Ready, ..) => updates.after_restart().map_or_else(|| say("Update available."), say),
        (Available, ..) => say("Update available."),
        (Off, _, Some(reason)) => say(reason),
        _ => say("Current version of the application."),
    };
    let current = updates.current;
    let number = row()
        .gap(4.0)
        .center_y()
        .child(text(current).font(font::MONO).color(app.colors.text_muted))
        .child(copy_button(
            app,
            "copy-version",
            &say("Copy version"),
            ButtonSize::Micro,
            move |_| current.to_owned(),
        ));
    named(app, "app-version")
        .after_title(number)
        .description(description)
        .control(control.build(app))
        .build(app)
}

fn legal(app: &App) -> [El; 2] {
    let policy = match telemetry_view::locked_off(app) {
        Some(off) => {
            t(app, "How we handle your data. {telemetryOff}", &[("telemetryOff", off.into())])
        }
        None => t(
            app,
            "How we handle your data, including the pseudonymous product usage data T3 Code collects.",
            &[],
        ),
    };
    let view = button("privacy-open", t(app, "View policy", &[]))
        .lead(Icon::ExternalLink)
        .on_press(|app, tx| open_link(app, tx, PRIVACY_POLICY));
    let licenses = button("licenses-open", t(app, "View licenses", &[]))
        .on_press(|app, tx| app.emit(tx, Navigate(Route::Settings("open-source-licenses"))));
    [
        named(app, "privacy-policy").description(policy).control(view.build(app)).build(app),
        named(app, "open-source-licenses")
            .description(t(
                app,
                "Notices for dependencies, assets, and optional tools used by T3 Code.",
                &[],
            ))
            .control(licenses.build(app))
            .build(app),
    ]
}

#[derive(Default)]
struct Cli {
    launcher: Option<Result<t3_native::cli::Launcher, String>>,
    busy: bool,
}

fn load_cli(app: &mut App, change: bool) {
    let Some(handle) = app.handle.clone() else { return };
    let state = app.get_mut::<Cli>();
    if state.busy {
        return;
    }
    state.busy = true;
    let action = if change { state.launcher.take().and_then(Result::ok) } else { None };
    let _ = rune::task::spawn("cli-command", move || {
        let error = action.and_then(|launcher| {
            let title =
                if launcher.installed { "Could not remove t3" } else { "Could not install t3" };
            launcher.change().err().map(|error| (title, error.to_string()))
        });
        let launcher = t3_native::cli::launcher().map_err(|error| error.to_string());
        handle.update(move |app: &mut App, tx| {
            app.insert(Cli { launcher: Some(launcher), busy: false });
            if let Some((title, reason)) = error {
                toast(app, tx, Toast::error(t(app, title, &[])).description(reason));
            }
        });
    });
}

fn cli_row(app: &App) -> El {
    let state = app.get::<Cli>();
    let row = named(app, "cli-command");
    let row = match &state.launcher {
        Some(Ok(launcher)) => {
            let name = launcher.name;
            let description = if launcher.installed {
                let path = launcher.path.display().to_string();
                let words = if launcher.on_path {
                    "Installed at {path}. Open a new terminal to use it."
                } else {
                    "Installed at {path}, which is not on your PATH yet. Add its folder to your PATH to use it."
                };
                t(app, words, &[("path", path.into())])
            } else if name == "t3" {
                t(app, "Run T3 Code's CLI as t3 from any terminal.", &[])
            } else {
                t(app, "Another t3 is installed. Use t3-rune to run this app’s CLI.", &[])
            };
            let action = if launcher.installed { "Remove" } else { "Install" };
            let change = button("cli-action", t(app, action, &[]))
                .disabled(state.busy)
                .on_press(|app, _| load_cli(app, true));
            let path = (launcher.installed && !launcher.on_path).then(|| {
                let local = launcher.path.parent().is_some_and(|dir| dir.ends_with(".local/bin"));
                let dir = if local { ".local/bin" } else { "bin" };
                let command = if cfg!(windows) {
                    format!(r#"$env:Path += ";$HOME/{dir}""#)
                } else {
                    format!(r#"export PATH="$PATH:$HOME/{dir}""#)
                };
                button("copy-path-command", t(app, "Copy PATH command", &[]))
                    .on_press(move |_, tx| t3_ui::copy(tx, command.clone()))
                    .build(app)
            });
            let controls = rune::row().gap(8.0).flex_wrap().children(path).child(change.build(app));
            row.description(description).control(controls)
        }
        Some(Err(error)) => row.description(error.clone()),
        None => row,
    };
    row.build(app).on_mount(|app: &mut App, _| load_cli(app, false))
}
