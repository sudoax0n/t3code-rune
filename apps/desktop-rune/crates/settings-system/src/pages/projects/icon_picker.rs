//! Project settings around the icon picker shared with thread groups.

use rune::Tx;
use t3_core::App;
use t3_images::icon_picker::{self, Draft};
use t3_prefs::t;
use t3_sidebar_chrome::Member;
use t3_store::ProjectChange;
use t3_ui::{Button, Dialog};

use super::update;

const DIALOG: &str = "project-icon-picker";

#[derive(Default)]
struct Picker {
    draft: Option<Draft>,
    members: Vec<Member>,
}

pub fn register(app: &mut App) {
    app.insert(Picker::default());
}

pub fn open(app: &mut App, tx: &mut Tx, title: &str, members: &[Member]) {
    let now = members.first().and_then(|member| member.project.project_icon.clone());
    let mut draft = icon_picker::draft(title, now);
    // Projects start with a suggested icon even when they have none saved.
    draft.selected = true;
    *app.get_mut::<Picker>() = Picker { draft: Some(draft), members: members.to_vec() };
    t3_ui::open(app, tx, DIALOG);
}

fn edit(app: &mut App) -> Option<&mut Draft> {
    app.get_mut::<Picker>().draft.as_mut()
}

fn save(app: &mut App, tx: &mut Tx) {
    let Some(draft) = &app.get::<Picker>().draft else { return };
    let Some(icon) = draft.result() else { return };
    let members = app.get::<Picker>().members.clone();
    let change = ProjectChange {
        project_icon: Some(Some(icon)),
        favicon_path: Some(None),
        ..Default::default()
    };
    t3_ui::close(app, tx, DIALOG);
    update(app, tx, &members, &change, "Failed to update project icon");
}

pub fn dialog(app: &App) {
    let Some(draft) = &app.get::<Picker>().draft else { return };
    Dialog::new(DIALOG, t(app, "Choose project icon", &[]))
        .description(t(app, "Choose an icon, emoji, or monogram.", &[]))
        .width(448.0)
        .build(app, |dialog| {
            let dialog = dialog.child(icon_picker::preview(app, draft));
            icon_picker::fields(app, dialog, draft, edit, save)
                .cancel(t(app, "Cancel", &[]))
                .action(
                    Button::new(t(app, "Save icon", &[]))
                        .key("project-icon-save")
                        .primary()
                        .disabled(draft.result().is_none())
                        .on_press(save),
                )
        });
}
