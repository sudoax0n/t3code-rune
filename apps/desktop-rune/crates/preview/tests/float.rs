//! A page over the chat, used with the pointer as a person would.
#![cfg(not(any(target_os = "macos", windows)))]

use rune::{AppSpec, Env, Runtime, el};
use t3_core::{App, Route};
use t3_preview::scene;

const ROOM: (f32, f32) = (900.0, 640.0);

fn floating() -> Runtime<App> {
    let app = rune::App::new(AppSpec::new("Float", ROOM, App::default, |app: &App, cx| {
        let Route::Thread(thread) = &app.route else { return el() };
        let page = if scene::floats(app, thread) {
            t3_preview::floating(app, cx, thread)
        } else {
            t3_preview::panel(app, cx, thread)
        };
        el().w_full().h_full().child(page)
    }));
    let handle = app.handle();
    let mut rt = app.headless_runtime(ROOM, Env::default());
    rt.state.handle = Some(handle.clone());
    let state = &mut rt.state;
    let folder = std::env::temp_dir().join(format!("t3-float-{}", t3_store::new_id()));
    t3_web_view::pretend();
    t3_store::register(state);
    t3_prefs::register_in(state, &folder);
    t3_ui::register(state);
    t3_preview::register(state);
    let thread = t3_store::fixtures::fill(state).long;
    scene::own(state, thread.environment.clone());
    state.route = Route::Thread(thread.clone());
    handle.update(move |app: &mut App, tx| {
        t3_preview::open_url(app, tx, &thread, "http://shop.test/");
    });
    rest(&mut rt);
    rt
}

fn rest(rt: &mut Runtime<App>) {
    for _ in 0..60 {
        rt.frame(0.016);
    }
}

fn rect(rt: &Runtime<App>, key: &str) -> Option<[f32; 4]> {
    let found = rt.elements().into_iter().find(|it| it.key.as_deref() == Some(key));
    found.map(|it| it.rect.map(f32::round))
}

fn frame(rt: &Runtime<App>) -> [f32; 4] {
    rect(rt, "browser-float").expect("it floats")
}

fn drag(rt: &mut Runtime<App>, from: [f32; 2], by: [f32; 2]) {
    rt.pointer_move(from[0], from[1]);
    rt.pointer_down(from[0], from[1]);
    for step in 1..=10 {
        let part = step as f32 / 10.0;
        rt.pointer_move(from[0] + by[0] * part, from[1] + by[1] * part);
        rt.frame(0.016);
    }
    rt.pointer_up(from[0] + by[0], from[1] + by[1]);
    rest(rt);
}

#[test]
fn it_moves_resizes_and_goes_back_to_the_panel() {
    let mut rt = floating();
    let Route::Thread(thread) = rt.state.route.clone() else { unreachable!() };
    let asked = |rt: &Runtime<App>| scene::page(&rt.state).expect("the page").asked();
    let opened = asked(&rt).iter().filter(|what| what.starts_with("open ")).count();
    rt.update(|app, tx| t3_preview::float_current(app, tx, &thread, &thread));
    rest(&mut rt);
    let [x, y, width, height] = frame(&rt);
    assert_eq!((x + width, y), (888.0, 12.0));

    drag(&mut rt, [872.0, 28.0], [-300.0, 200.0]);
    assert_eq!(frame(&rt), [x - 300.0, y + 200.0, width, height]);
    drag(&mut rt, [x - 300.0, y + 200.0 + height], [-80.0, 80.0 * height / width]);
    let [left, top, wide, tall] = frame(&rt);
    assert_eq!((left, top, wide), (x - 380.0, y + 200.0, width + 80.0));
    assert!((tall / wide - height / width).abs() < 0.01);

    rt.update(|app, tx| t3_preview::float_current(app, tx, &thread, &thread));
    rest(&mut rt);
    assert_eq!(frame(&rt), [left, top, wide, tall], "a new reveal keeps the chosen frame");

    rt.click("browser-float-dock");
    rest(&mut rt);
    assert!(rect(&rt, "browser-float").is_none() && rect(&rt, "browser-page").is_some());
    let now = asked(&rt).iter().filter(|what| what.starts_with("open ")).count();
    assert_eq!(now, opened, "the page never loads again");
}

#[test]
fn a_focused_player_can_be_docked_with_the_keyboard() {
    let mut rt = floating();
    let Route::Thread(thread) = rt.state.route.clone() else { unreachable!() };
    rt.update(|app, tx| t3_preview::float_current(app, tx, &thread, &thread));
    rest(&mut rt);
    rt.update(|_, tx| tx.focus("browser-float-dock", true));
    rt.key(rune::KeyEvent { key: rune::Key::Enter, mods: Default::default() });
    rest(&mut rt);
    assert!(!scene::floats(&rt.state, &thread));
    assert!(rect(&rt, "browser-page").is_some());
}
