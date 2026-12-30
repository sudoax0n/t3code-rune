//! A video in the text of a pull request or issue. Pressing it plays it over the whole window.

use rune::{Cursor, El, PlayerState, SurfaceFit, Tx, col, el, row, text};
use t3_core::App;
use t3_markdown::Video;
use t3_prefs::t;
use t3_ui::{Button, ButtonSize, Icon, font};

use crate::media::{self, Source};
use crate::playback;
use crate::viewer::show_video;

/// The tallest it gets, for a narrow recording in a wide page.
const TALLEST: f32 = 480.0;

pub(crate) fn video(app: &App, video: &Video<'_>) -> El {
    let public = Source::url(video.url);
    let signed = video.signed.as_ref();
    let signed = signed.map(|(environment, ask)| Source::resource(environment, ask));
    // A server that cannot sign it leaves the address anyone could open.
    let source = signed.clone().filter(|source| !media::is_refused(app, source));
    let source = source.unwrap_or_else(|| public.clone());
    let player = media::poster(app, &source);
    let name = match video.name {
        "" => t!(app, "Pull request video"),
        name => name.to_owned(),
    };
    let c = &app.colors;
    let frame = el()
        .key(format!("video-{}", video.url))
        .aspect_fit(16.0 / 9.0)
        .max_h(TALLEST)
        .radius(8.0)
        .clip_rounded(8.0)
        .role("group")
        .label(name.clone());
    let Some(player) = player else {
        return col().w_full().child(frame.fill(c.surface).label(t!(app, "Loading video")));
    };
    if let PlayerState::Failed(_) = player.state() {
        return failed(app, video, [Some(public), signed]);
    }
    let play = move |app: &mut App, tx: &mut Tx| {
        show_video(app, tx, name.clone(), source.clone(), None, None);
    };
    let screen = el()
        .key("screen")
        .w_full()
        .h_full()
        .video(&player, SurfaceFit::Fit)
        .cursor(Cursor::Pointer)
        .on_press(play.clone());
    let button = row()
        .child(playback::play_button(app, "play", false).on_press(play).build(app))
        .radius(8.0)
        .fill(c.canvas.alpha(0.7))
        .padding(4.0)
        .h(36.0)
        .pin(Some(8.0), None, None, Some(8.0));
    col().w_full().child(frame.fill(rune::Color::BLACK).child(screen).child(button))
}

fn failed(app: &App, video: &Video<'_>, sources: [Option<Source>; 2]) -> El {
    let c = &app.colors;
    let mut words = t!(app, "Video unavailable");
    if !video.name.is_empty() {
        words = format!("{words} \u{b7} {}", video.name);
    }
    let url = video.url.to_owned();
    let retry = Button::new(t!(app, "Retry video"))
        .key("retry")
        .size(ButtonSize::Sm)
        .lead(Icon::RotateCw)
        .on_press(move |app, _| {
            sources.iter().flatten().for_each(|source| media::retry(app, source));
        });
    let open = Button::new(t!(app, "Open original"))
        .key("open")
        .size(ButtonSize::Sm)
        .lead(Icon::ExternalLink)
        .on_press(move |app, tx| t3_ui::open_link(app, tx, &url));
    col()
        .key(format!("video-{}", video.url))
        .w_full()
        .min_h(140.0)
        .padding(16.0)
        .gap(12.0)
        .center()
        .radius(8.0)
        .fill(c.surface)
        .child(text(words).font(font::BODY).color(c.text_muted).wrap())
        .child(row().gap(8.0).flex_wrap().center().child(retry.build(app)).child(open.build(app)))
}
