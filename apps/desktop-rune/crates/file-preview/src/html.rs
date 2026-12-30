//! Render the editor snapshot offline. No file URL, server session or app bridge
//! is available to the document.

use std::collections::HashMap;

use rune::{Cx, El, col, el};
use t3_core::App;
use t3_web_view::{Content, Event, Framed, WebView};

use crate::{FileKey, OpenFile, TextFile, document, states};

#[derive(Default)]
pub struct Pages {
    next: u64,
    mounted: HashMap<String, Frame>,
}

struct Frame {
    turn: u64,
    view: Option<WebView>,
}

pub fn page(app: &App, cx: &mut Cx<App>, key: &FileKey, file: &OpenFile, text: &TextFile) -> El {
    let fallback = || {
        let Some(page) = &text.page else {
            let message = t3_prefs::t(app, "Could not load this page.", &[]);
            return states::failure(app, key, message, true);
        };
        let scroll = format!("{}:rendered:scroll", key.id());
        let width =
            cx.layout_size(&scroll).map_or(760.0, |[wide, _]| (wide - 48.0).clamp(1.0, 760.0));
        document(scroll, el().w(width).child(page.draw(app, width, 1.0)))
    };
    if !t3_web_view::frames_supported() {
        return fallback();
    }
    let window = app.window().map(|id| id.to_string()).unwrap_or_default();
    let id =
        format!("{}:html:{window}:{}:{}", key.id(), file.request, text.edit.content_revision());
    let (shown, hidden, key) = (id.clone(), id.clone(), key.clone());
    let host = el().w_full().grow(1.0).min_h(0.0);
    let frame = app.get::<Pages>().mounted.get(&id);
    let content = match frame.and_then(|frame| frame.view.as_ref()) {
        Some(view) => view.place(host, app.colors.is_dark(), std::rc::Rc::new(|_| false)),
        None if frame.is_none() => states::loading(app),
        None => fallback(),
    };
    col()
        .key(id)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_mount(move |app: &mut App, _| open(app, &key, &shown))
        .on_unmount(move |app: &mut App, _| {
            app.get_mut::<Pages>().mounted.remove(&hidden);
        })
        .child(content)
}

fn open(app: &mut App, key: &FileKey, id: &str) {
    let Some(text) = app.get::<crate::Files>().text(key) else { return };
    let page = Framed::document(key.name().to_owned(), text.edit.text.clone());
    let pages = app.get_mut::<Pages>();
    pages.next += 1;
    let turn = pages.next;
    let name = id.to_owned();
    let view = WebView::new(app, Content::Framed(page), move |app, _, event| {
        if matches!(event, Event::Failed { .. } | Event::Crashed | Event::Gone(_) | Event::Closed)
            && let Some(frame) = app.get_mut::<Pages>().mounted.get_mut(&name)
            && frame.turn == turn
        {
            frame.view = None;
        }
    });
    app.get_mut::<Pages>().mounted.insert(id.into(), Frame { turn, view });
}
