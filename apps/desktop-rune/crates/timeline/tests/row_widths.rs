//! Rows that depend on their own width follow the chat's.

use rune::{AppSpec, Cx, Env, Runtime, el};
use t3_core::intent::Navigate;
use t3_core::{App, Route, Slot};
use t3_prefs::client::{self, ChatWidth, HtmlPreviewWidth};
use t3_store::fixtures;

fn page_size(rt: &Runtime<App>) -> [f32; 2] {
    let is_page = |key: &str| key.starts_with("page:") && key.ends_with(":drawn");
    let page = rt.elements().into_iter().find(|it| it.key.as_deref().is_some_and(is_page));
    let [_, _, width, height] = page.expect("the page is on screen").rect;
    [width, height]
}

#[test]
fn a_page_on_screen_takes_the_height_for_its_new_width() {
    let size = (1600.0, 900.0);
    let view = |app: &App, cx: &mut Cx<App>| app.slot(&Slot::Timeline, cx).unwrap_or_else(el);
    let mut rt = rune::App::new(AppSpec::new("Timeline", size, App::default, view))
        .headless_runtime(size, Env::new(true, 1.0));
    let settings = std::env::temp_dir().join(format!("t3-row-widths-{}", std::process::id()));
    rt.update(|app, tx| {
        t3_store::register(app);
        t3_prefs::register_in(app, &settings);
        t3_ui::register(app);
        t3_markdown::register(app);
        t3_model_picker::register(app);
        t3_chat_pages::register(app);
        t3_timeline_work::register(app);
        t3_timeline_user::register(app);
        t3_timeline_cards::register(app);
        t3_timeline::register(app);
        t3_thread_find::register(app);
        app.on::<Navigate>(|app, _, Navigate(route)| app.route = route.clone());
        let thread = fixtures::fill(app).long;
        app.emit(tx, Navigate(Route::Thread(thread.clone())));
        fixtures::add_page(app, tx, &thread);
    });
    let settle = |rt: &mut Runtime<App>| (0..60).for_each(|_| _ = rt.frame(1.0 / 60.0));
    settle(&mut rt);
    assert_eq!(page_size(&rt), [728.0, 600.0]);

    rt.update(|app, tx| {
        client::update(app, tx, |settings| {
            settings.chat_width = ChatWidth::Wide;
            settings.html_preview_width = HtmlPreviewWidth::Wide;
        });
    });
    settle(&mut rt);
    assert_eq!(page_size(&rt), [1144.0, 300.0]);
    std::fs::remove_dir_all(settings).ok();
}
