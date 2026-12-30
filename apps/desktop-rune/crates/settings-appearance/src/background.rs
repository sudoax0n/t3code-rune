//! A picture of the person's own behind conversations, and how strongly it shows.

use std::path::PathBuf;

use rune::image::{ImageLimits, raster_rgba_contain};
use rune::{El, Pixels, SurfaceFit, Tx, el, row};
use rune_kit::Slider;
use t3_core::App;
use t3_prefs::{t, ui_state};
use t3_ui::{Button, ButtonKind, ButtonSize, SettingsRow, choose_files};

use crate::in_background;

const FILE: &str = "appearance.background";
const STRENGTH: &str = "appearance.background-strength";
const DEFAULT_STRENGTH: f32 = 40.0;
const TYPES: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

#[derive(Default)]
struct Background {
    file: Option<PathBuf>,
    pixels: Option<Pixels>,
}

pub(crate) fn register(app: &mut App) {
    app.insert(Background::default());
    let file = ui_state::get(app, FILE);
    load(app, file);
}

/// Reads the picture away from the window, no larger than a screen.
fn load(app: &mut App, file: Option<PathBuf>) {
    *app.get_mut::<Background>() = Background { file: file.clone(), pixels: None };
    let Some(path) = file else { return };
    let read = {
        let path = path.clone();
        move || {
            let bytes = std::fs::read(path).ok()?;
            raster_rgba_contain(&bytes, 1920, 1080, ImageLimits::new()).ok()
        }
    };
    in_background(app, read, move |app, _, picture| {
        let background = app.get_mut::<Background>();
        // Another one may have been picked in the meantime.
        if background.file.as_ref() == Some(&path) {
            background.pixels =
                picture.map(|(width, height, rgba)| Pixels::from_rgba(width, height, rgba));
        }
    });
}

fn choose(app: &mut App, file: Option<PathBuf>) {
    ui_state::set(app, FILE, &file);
    load(app, file);
}

fn strength(app: &App) -> f32 {
    ui_state::get(app, STRENGTH).unwrap_or(DEFAULT_STRENGTH)
}

/// The picture, to go behind everything else in a conversation.
pub fn layer(app: &App) -> Option<El> {
    let pixels = app.try_get::<Background>()?.pixels.as_ref()?;
    let veil = app.colors.canvas.alpha(1.0 - (strength(app) / 100.0).clamp(0.0, 1.0));
    let layer = || el().absolute(0.0, 0.0).w_full().h_full();
    let picture = layer().pixels_fit(pixels, SurfaceFit::Fill);
    Some(layer().key("background").a11y_hidden().child(picture).child(layer().fill(veil)))
}

pub(crate) fn setting(app: &App) -> El {
    let small = |label: &str, key: &str| {
        Button::new(t(app, label, &[])).key(key).kind(ButtonKind::GhostMuted).size(ButtonSize::Sm)
    };
    let pick = small("Choose…", "background-choose").on_press(|app: &mut App, tx: &mut Tx| {
        let title = t(app, "Background picture", &[]);
        choose_files(tx, &title, &[("Pictures", &TYPES)], |app, paths, _| {
            choose(app, paths.into_iter().next());
        });
    });
    let mut control = row().gap(8.0).items_center();
    if app.get::<Background>().file.is_some() {
        let value = strength(app);
        let slide = Slider::new("background-strength", value)
            .label(t(app, "Strength", &[]))
            .hide_label()
            .value_text(format!("{value:.0}%"))
            .range(5.0..=100.0)
            .step(5.0)
            .fill()
            .on_change_tx(|app: &mut App, value: f32, _: bool, _: &mut Tx| {
                ui_state::set(app, STRENGTH, &value);
            })
            .build(&app.kit);
        let remove = small("Remove", "background-remove");
        control = control
            .child(el().w(140.0).child(slide))
            .child(remove.on_press(|app: &mut App, _: &mut Tx| choose(app, None)).build(app));
    }
    SettingsRow::new("background-picture", t(app, "Background picture", &[]))
        .description(t(app, "Show a picture of your own behind conversations.", &[]))
        .control(control.child(pick.build(app)))
        .build(app)
}
