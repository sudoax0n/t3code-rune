//! Dictate into a comment using the same destination and consent as the message composer.

use std::rc::Rc;

use rune::{El, TextEdit, Tx};
use t3_core::{App, EnvironmentId};
use t3_prefs::t;
use t3_store::Store;
use t3_ui::{Button, ButtonKind, ButtonSize, Icon};

use crate::voice::{self, Draft, Phase, Target};

/// A comment only accepts text. Keep any edits made while waiting for transcription.
pub fn microphone(
    app: &App,
    owner: &str,
    environment: &EnvironmentId,
    project: Option<&str>,
    read: impl Fn(&App) -> Option<&TextEdit> + 'static,
    write: impl Fn(&mut App) -> Option<&mut TextEdit> + 'static,
    changed: impl Fn(&mut App) + 'static,
) -> Option<El> {
    let phase = voice::phase(app, owner);
    let idle = matches!(phase, Phase::Idle | Phase::Error);
    if idle && (!voice::available(app, owner) || matches!(voice::consent::choice(app), Some(None)))
    {
        return None;
    }
    let recording = phase == Phase::Recording;
    let label = match phase {
        Phase::Error if voice::retries(app, owner) => "Retry transcription",
        Phase::Idle | Phase::Error => "Start voice input",
        Phase::Preparing => "Starting…",
        Phase::Recording => "Stop voice input",
        Phase::Transcribing => "Transcribing…",
        Phase::PostProcessing => "Cleaning up…",
    };
    let label = t(app, label, &[]);
    let target = target(app, owner, environment, project, read, write, changed);
    let key = format!("comment-mic-{owner}");
    let leaving = owner.to_owned();
    let button = Button::icon(if recording { Icon::Square } else { Icon::Mic }, label.clone())
        .key(key)
        .kind(if recording || phase == Phase::Error {
            ButtonKind::GhostDanger
        } else {
            ButtonKind::GhostMuted
        })
        .size(ButtonSize::Xs)
        .disabled(!idle && !recording)
        .tooltip(
            voice::error(app, owner).map_or(label.clone(), |message| format!("{label}\n{message}")),
        )
        .on_press(move |app, tx| match voice::phase(app, &target.owner) {
            Phase::Recording => voice::stop(app),
            Phase::Idle | Phase::Error => voice::start(app, tx, target.clone()),
            _ => {}
        })
        .build(app);
    Some(button.on_unmount(move |app: &mut App, _: &mut Tx| {
        cancel(app, &leaving);
    }))
}

/// A setup dialog may still hold the target even though no microphone is active yet.
pub fn cancel(app: &mut App, owner: &str) {
    if app.try_get::<voice::Voice>().is_none() {
        return;
    }
    app.get_mut::<voice::Voice>().setup.forget(owner);
    if voice::phase(app, owner) != Phase::Idle {
        voice::cancel(app);
    }
}

fn target(
    app: &App,
    owner: &str,
    environment: &EnvironmentId,
    project: Option<&str>,
    read: impl Fn(&App) -> Option<&TextEdit> + 'static,
    write: impl Fn(&mut App) -> Option<&mut TextEdit> + 'static,
    changed: impl Fn(&mut App) + 'static,
) -> Target {
    Target {
        owner: owner.into(),
        environment: environment.clone(),
        project: project.map(String::from),
        project_name: project
            .and_then(|id| app.try_get::<Store>()?.project(environment, id))
            .map(|p| p.title.clone()),
        read_draft: Rc::new(move |app| {
            let edit = read(app)?;
            let (start, end) = edit.range();
            Some(Draft { text: edit.text.to_string(), selection: start..end })
        }),
        commit_draft: Rc::new(move |app, _, text, selection| {
            let Some(edit) = write(app) else { return };
            edit.set_selection(0, edit.text.len());
            edit.insert(&text);
            edit.set_selection(selection.start, selection.end);
            changed(app);
        }),
        attach: None,
        cleanup: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transcript_preserves_selection_undo_and_does_not_recreate_a_closed_comment() {
        let mut app = App::default();
        let mut edit = TextEdit::new("A test".to_owned());
        edit.set_selection(2, 6);
        app.insert(Some(edit));
        app.insert(0u32);
        let target = target(
            &app,
            "quote",
            &"work".into(),
            None,
            |app| app.get::<Option<TextEdit>>().as_ref(),
            |app| app.get_mut::<Option<TextEdit>>().as_mut(),
            |app| *app.get_mut::<u32>() += 1,
        );
        let draft = (target.read_draft)(&app).unwrap();
        assert_eq!(draft.selection, 2..6);
        let mut tx = Tx::default();
        (target.commit_draft)(&mut app, &mut tx, "A note".into(), 6..6);
        let edit = app.get_mut::<Option<TextEdit>>().as_mut().unwrap();
        assert_eq!(&*edit.text, "A note");
        assert_eq!(edit.range(), (6, 6));
        edit.undo();
        assert_eq!(&*edit.text, "A test");
        app.insert(None::<TextEdit>);
        assert!((target.read_draft)(&app).is_none());
        (target.commit_draft)(&mut app, &mut tx, "Late".into(), 4..4);
        assert!(app.get::<Option<TextEdit>>().is_none());
        assert_eq!(*app.get::<u32>(), 1);
    }
}
