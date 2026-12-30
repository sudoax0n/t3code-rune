//! A read-only picture of one tab. Like serverPictureInPicture.ts it keeps watching when the
//! panel closes, without taking control of the page or changing its viewport.

use std::time::Duration;

use rune::{Cx, El, Key, SharedWindowSpec, SurfaceFit, Tx, WindowHandle, WindowOptions, el};
use t3_core::{App, ThreadRef};
use t3_ui::after;

use crate::frames::Painter;
use crate::sessions::TabId;
use crate::state::{self, Browser, browser, browser_mut};
use crate::stream::{Event, Stream};
use crate::web_tabs;

pub struct Picture {
    thread: ThreadRef,
    tab: TabId,
    key: String,
    window: WindowHandle,
    painter: Painter,
    stream: Option<Stream>,
}

pub fn showing(app: &App) -> bool {
    let state = browser(app);
    state.picture.as_ref().is_some_and(|picture| {
        state.shown.as_ref() == Some(&picture.thread)
            && state.tab().is_some_and(|tab| tab.tab_id == picture.tab)
    })
}

pub fn disconnected(state: &mut Browser, environment: &str) {
    if state
        .picture
        .as_ref()
        .is_some_and(|it| it.stream.is_some() && &*it.thread.environment == environment)
    {
        close(state);
    }
}

fn close(state: &mut Browser) {
    if let Some(picture) = state.picture.take() {
        picture.window.close();
        if picture.stream.is_none() {
            state.web.release_picture(&picture.tab);
        }
    }
}

pub fn settle(state: &mut Browser) {
    let Some(picture) = &state.picture else { return };
    let entry = state.threads.get(&picture.thread);
    if !entry.is_some_and(|entry| entry.tabs.visible().any(|tab| tab.tab_id == picture.tab)) {
        close(state);
    }
}

pub fn toggle(app: &mut App, tx: &mut Tx) {
    if showing(app) {
        return close(browser_mut(app));
    }
    let Some((thread, tab)) = browser(app).shown.clone().zip(browser(app).tab()) else { return };
    if !crate::capture::can_capture(app) {
        return;
    }
    let key = format!("preview-{}", t3_store::new_id());
    let title = tab.title().unwrap_or("T3 Code Rune").to_owned();
    let (tab, native) = (tab.tab_id.clone(), tab.is_own());
    let painter = match Painter::new(|| {}) {
        Ok(painter) => painter,
        Err(error) => {
            return state::failed(app, tx, "Unable to pop out preview", &error.to_string());
        }
    };
    let stream = if native {
        None
    } else {
        let (Some(live), Some(handle)) = (&browser(app).live, app.handle.clone()) else { return };
        let sink = painter.sink.clone();
        if let Some(frame) = live.painter.as_ref().and_then(|it| it.sink.latest()) {
            sink.push(frame.to_vec());
        }
        let opened = key.clone();
        let watch = Stream::open(
            live.target.clone(),
            (1280, 800),
            false,
            move |event| {
                if let Event::Ended(_) = event {
                    let ended = opened.clone();
                    handle.update(move |app: &mut App, _| {
                        if browser(app).picture.as_ref().is_some_and(|it| it.key == ended) {
                            close(browser_mut(app));
                        }
                    });
                }
            },
            move |frame| sink.push(frame),
        );
        match watch {
            Ok(stream) => Some(stream),
            Err(error) => {
                return state::failed(app, tx, "Unable to pop out preview", &error.to_string());
            }
        }
    };
    close(browser_mut(app));
    let spec = SharedWindowSpec::new(key.clone(), title, (480.0, 300.0), view)
        .options(WindowOptions::default().always_on_top(true))
        .min_size((240.0, 150.0))
        .on_key(|_, key, tx| {
            if key.key != Key::Escape {
                return false;
            }
            tx.close_window();
            true
        })
        .on_close(|app, tx| {
            if browser(app)
                .picture
                .as_ref()
                .is_some_and(|it| Some(it.key.as_str()) == tx.window_key())
            {
                close(browser_mut(app));
            }
        })
        .on_open_failed(|app, why, tx| {
            if browser(app).picture.as_ref().is_some_and(|it| it.window.is_closed()) {
                close(browser_mut(app));
                state::failed(app, tx, "Unable to pop out preview", why);
            }
        });
    let window = tx.open_shared_window(spec);
    browser_mut(app).picture = Some(Picture { thread, tab, key, window, painter, stream });
    if native {
        snapshot(app);
    }
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    let area = el().w_full().h_full().fill(app.colors.canvas);
    match &browser(app).picture {
        Some(picture) if cx.window_key() == Some(picture.key.as_str()) => {
            area.pixels_fit(&picture.painter.pixels, SurfaceFit::Fit)
        }
        _ => area,
    }
}

pub fn holds(state: &Browser, tab: &TabId) -> bool {
    state.picture.as_ref().is_some_and(|it| it.tab == *tab && it.stream.is_none())
}

// Native views belong to their original window. Request one snapshot at a time, so a slow page
// cannot build a queue of images on the UI thread.
fn snapshot(app: &App) {
    let Some(picture) = &browser(app).picture else { return };
    if let Some(page) = web_tabs::page(app, &picture.tab) {
        page.take_picture(picture.key.as_str().into());
    }
}

pub fn received(app: &App, key: &str, png: Option<Vec<u8>>) {
    let Some(picture) = browser(app).picture.as_ref().filter(|it| it.key == key) else { return };
    if let Some(frame) = png {
        picture.painter.sink.push(frame);
    }
    let key = picture.key.clone();
    after(app, Duration::from_millis(100), move |app, _| {
        if browser(app).picture.as_ref().is_some_and(|it| it.key == key) {
            snapshot(app);
        }
    });
}

#[cfg(all(test, not(any(target_os = "macos", windows))))]
mod tests {
    use super::*;
    use crate::sessions::Session;

    #[test]
    fn a_picture_stays_with_its_tab_until_that_tab_closes() {
        let host =
            rune::App::new(rune::AppSpec::new("test", (320.0, 240.0), App::default, |_, _| el()));
        let mut app = App::default();
        app.handle = Some(host.handle());
        app.insert(Browser::default());
        t3_web_view::pretend();
        let thread = ThreadRef { environment: "local".into(), thread: "one".into() };
        crate::scene::own(&mut app, thread.environment.clone());
        let page: TabId = "page".into();
        let state = browser_mut(&mut app);
        state.shown = Some(thread.clone());
        state
            .threads
            .entry(thread.clone())
            .or_default()
            .tabs
            .open_own(Session { tab_id: page.clone(), ..Default::default() });
        web_tabs::settle(&mut app);
        toggle(&mut app, &mut Tx::default());
        assert!(showing(&app));
        browser_mut(&mut app).shown = None;
        web_tabs::settle(&mut app);
        settle(browser_mut(&mut app));
        assert!(!showing(&app));
        assert!(holds(browser(&app), &page));
        browser_mut(&mut app).threads.get_mut(&thread).unwrap().tabs.remove(&page);
        settle(browser_mut(&mut app));
        assert!(browser(&app).picture.is_none());
    }
}
