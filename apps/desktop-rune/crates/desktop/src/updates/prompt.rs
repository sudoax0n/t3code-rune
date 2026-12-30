//! Review a release before downloading, then ask separately before interrupting work.

use rune::{Cx, El, Tx, col, el, text};
use rune_kit::{Markdown, MarkdownStyle};
use t3_core::{App, Slot};
use t3_prefs::t;
use t3_ui::{Button, Dialog, close, font, link, open, open_link};

use super::{UpdateStatus, check, fetch, install, updates};

const KEY: &str = "app-update";

pub(super) fn register(app: &mut App) {
    app.fill(Slot::Overlay(KEY), dialog);
}

pub fn review(app: &mut App, tx: &mut Tx) {
    open(app, tx, KEY);
}

/// The dialog follows an in-flight check too, including one started in the background.
pub(crate) fn check_from_menu(app: &mut App, tx: &mut Tx) {
    check(app, tx);
    review(app, tx);
}

fn dialog(app: &App, _: &mut Cx<App>) -> El {
    if t3_ui::is_open(app, KEY) {
        draw(app);
    }
    el().absolute(0.0, 0.0).size(0.0, 0.0)
}

fn draw(app: &App) {
    use UpdateStatus::*;
    let state = updates(app);
    let status = state.status;
    let version = state.version.as_deref().unwrap_or_default();
    let said = |source: &str| {
        t(app, source, &[("version", version.into()), ("current", state.current.into())])
    };
    let title = said(match status {
        Off => "Updates unavailable",
        Idle | Checking => "Checking for updates…",
        UpToDate => "You're up to date!",
        Available => "Update available",
        Downloading => "Update downloading",
        Ready => "Update ready",
        Installing => "Installing update…",
        Manual => "Manual update required",
        Failed => "Update check failed",
    });
    let mut dialog = Dialog::new(KEY, title).alert();
    let description = match status {
        UpToDate => Some(said("T3 Code Rune {current} is currently the newest version available.")),
        Available => Some(said("T3 Code Rune {current} → {version}")),
        Downloading => Some(said("T3 Code Rune {version} is downloading.")),
        Ready => Some(said(
            "T3 Code Rune will restart to install {version}. Any running tasks will be interrupted.",
        )),
        Manual => Some(said("T3 Code Rune {version} is available.")),
        _ => None,
    };
    if let Some(description) = description {
        dialog = dialog.description(description);
    }
    dialog.build(app, |mut dialog| {
        if let Some(message) = &state.message {
            dialog =
                dialog.child(text(message).font(font::BODY).color(app.colors.text).wrap_anywhere());
        }
        if status == Ready
            && let Some(warning) = state.after_restart()
        {
            dialog = dialog
                .child(text(said(warning)).font(font::BODY).color(app.colors.text_muted).wrap());
        }
        if status == Manual {
            dialog = dialog.child(
                text(said(state.how_to_update()))
                    .font(font::BODY)
                    .color(app.colors.text_muted)
                    .wrap(),
            );
        }
        if matches!(status, Available | Manual) {
            dialog = dialog.width(576.0).scroll_body(440.0).child(release_notes(app));
        }
        let label = match status {
            Available => "Update",
            Ready => "Restart",
            Manual => "Open downloads",
            _ => return dialog.cancel(said("OK")),
        };
        let cancel = if status == Ready { "Later" } else { "Cancel" };
        let version = version.to_owned();
        dialog.cancel(said(cancel)).action(
            Button::new(said(label)).key("app-update-confirm").primary().on_press(
                move |app, tx| {
                    confirm(app, tx, status, &version);
                },
            ),
        )
    });
}

fn confirm(app: &mut App, tx: &mut Tx, status: UpdateStatus, version: &str) {
    let state = updates(app);
    if state.status != status || state.version.as_deref() != Some(version) {
        return;
    }
    close(app, tx, KEY);
    match status {
        UpdateStatus::Available => fetch(app, tx, true),
        UpdateStatus::Ready => install(app, tx),
        UpdateStatus::Manual => {
            if let Some(page) = updates(app).page() {
                open_link(app, tx, &page);
            }
        }
        _ => {}
    }
}

/// The same release appears on its own and alongside server and provider updates.
pub fn release_notes(app: &App) -> El {
    let state = updates(app);
    let Some(notes) = state.notes.as_deref().filter(|notes| !notes.trim().is_empty()) else {
        let message = t(app, "Release notes are unavailable.", &[]);
        let page = state.page().filter(|_| state.status != UpdateStatus::Manual);
        return col()
            .gap(6.0)
            .items_start()
            .child(text(message).font(font::BODY).color(app.colors.text_muted).wrap())
            .children(page.map(|url| link(app, &t(app, "View release", &[]), url)));
    };
    let style = MarkdownStyle::from_kit(&app.kit)
        .body_font(font::BODY)
        .heading_font(1, font::TITLE)
        .heading_font(2, font::HEADING)
        .heading_margin(2, 12.0, 6.0);
    Markdown::new(notes)
        .key("release-notes")
        .wrap_anywhere(true)
        .selectable(true)
        .on_link_tx(|app: &mut App, url, tx| {
            if url.starts_with("https://") || url.starts_with("http://") {
                open_link(app, tx, url);
            }
        })
        .render(&style)
        .w_full()
}
