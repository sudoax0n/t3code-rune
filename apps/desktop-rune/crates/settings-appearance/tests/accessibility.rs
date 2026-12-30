//! Settings for people who use a keyboard, a screen reader or a pointer without a wheel.

use rune::a11y::A11yAuditRule;
use rune::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, Tx, el};
use serde_json::Value;
use t3_core::intent::Navigate;
use t3_core::{App, Route, Slot};
use t3_settings_appearance::library;

fn view(app: &App, cx: &mut Cx<App>) -> El {
    library::themed(app, cx, |cx| {
        let Some(Route::Settings(section)) = app.modal else { return el() };
        let content = app.slot(&Slot::Settings(section), cx).unwrap_or_else(el);
        let content = t3_settings_general::frame(app, cx, section, content);
        let modal = t3_ui::page_modal(app, cx, "settings", "Settings", content);
        let page = el().w_full().h_full().fill(app.colors.canvas).child(modal);
        app.compose(page, cx)
    })
}

fn open(section: &'static str, size: (f32, f32)) -> Runtime<App> {
    let folder = std::env::temp_dir().join(format!("settings-a11y-{}", std::process::id()));
    let mut app = App::default();
    t3_ui::register(&mut app);
    t3_store::register(&mut app);
    t3_prefs::register_in(&mut app, &folder);
    t3_store::fixtures::fill(&mut app);
    t3_sidebar_chrome::register(&mut app);
    t3_sidebar_row::register(&mut app);
    t3_settings_general::register(&mut app);
    t3_settings_appearance::register(&mut app);
    t3_settings_providers::register(&mut app);
    t3_settings_tools::register(&mut app);
    t3_settings_system::register(&mut app);
    t3_settings_connections::register(&mut app);
    let tx = &mut Tx::default();
    library::set_mode(&mut app, tx, library::Mode::Dark);
    let route = Route::Settings(section);
    app.modal = Some(route.clone());
    let mut rt = Runtime::new(app, view, size, Env::new(true, 1.0));
    rt.update(move |app, tx| app.emit(tx, Navigate(route)));
    rt.settle_all();
    rt.frame(0.0);
    rt
}

/// Every page the navigation lists, and the ones opened from another page.
fn pages() -> Vec<&'static str> {
    let rt = open("general", (1440.0, 2000.0));
    let keys = rt.elements().into_iter().filter_map(|el| el.key);
    let listed = keys.filter_map(|key| key.strip_prefix("settings-nav-").map(str::to_owned));
    let listed = listed.filter(|id| !id.ends_with("selection") && !id.starts_with("list"));
    let mut pages: Vec<&'static str> = listed.map(|id| &*id.leak()).collect();
    pages.extend(["diagnostics", "open-source-licenses"]);
    pages
}

const WINDOW: (f32, f32) = (1440.0, 900.0);

/// The rectangle of the element at the end of this path of keys.
fn rect(rt: &Runtime<App>, scope: &str, key: &str) -> [f32; 4] {
    let inside = |el: &rune::ElementInfo| el.path.contains(scope) && el.key.as_deref() == Some(key);
    let found = rt.elements().into_iter().find(inside);
    found.unwrap_or_else(|| panic!("no {key} in {scope}")).rect
}

/// The part of the page's scroll bar that is dragged. It has no length when the page fits.
fn thumb(rt: &Runtime<App>, section: &str) -> [f32; 4] {
    rect(rt, &format!("settings-scroll-{section}-scroll-area/scroll-bar"), "thumb")
}

fn press(rt: &mut Runtime<App>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::NONE });
    wait(rt);
}

fn wait(rt: &mut Runtime<App>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

/// What a screen reader is given for the element whose path ends with `key`.
fn spoken(rt: &Runtime<App>, key: &str) -> Value {
    let nodes: Vec<Value> = serde_json::from_str(&rt.a11y_json()).unwrap();
    let ends = |node: &Value| node["p"].as_str().is_some_and(|path| path.ends_with(key));
    nodes.into_iter().find(ends).unwrap_or_else(|| panic!("{key} is not exposed"))
}

#[test]
fn a_long_page_scrolls_by_a_bar_that_is_always_there() {
    let mut rt = open("general", WINDOW);
    let bar = rt.elements().into_iter().find(|el| {
        el.path.contains("settings-scroll-general-scroll-area")
            && el.key.as_deref() == Some("scroll-bar")
    });
    assert!(bar.unwrap().opacity > 0.99, "shown without the pointer over it");

    let before = rect(&rt, "settings-frame", "settings-content")[1];
    let [x, y, w, h] = thumb(&rt, "general");
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 100.0);
    rt.pointer_up(x, y + 100.0);
    wait(&mut rt);
    assert!(
        rect(&rt, "settings-frame", "settings-content")[1] < before - 100.0,
        "dragging it scrolls"
    );
}

#[test]
fn a_page_that_fits_has_no_bar() {
    let rt = open("about", WINDOW);
    assert_eq!(thumb(&rt, "about")[3], 0.0);
}

#[test]
fn page_keys_move_the_page_as_soon_as_settings_open() {
    let mut rt = open("general", WINDOW);
    let top = |rt: &Runtime<App>, key: &str| rect(rt, "settings-frame", key)[1];
    let (page, list) = (top(&rt, "settings-content"), top(&rt, "settings-nav-general"));
    press(&mut rt, Key::PageDown);
    let down = top(&rt, "settings-content");
    assert!(down < page - 100.0);
    press(&mut rt, Key::End);
    assert!(top(&rt, "settings-content") < down);
    press(&mut rt, Key::Home);
    assert_eq!(top(&rt, "settings-content"), page);
    assert_eq!(top(&rt, "settings-nav-general"), list, "the list of pages stays put");
}

#[test]
fn a_screen_reader_hears_the_page_its_groups_and_what_each_setting_does() {
    let rt = open("general", WINDOW);
    assert_eq!(spoken(&rt, "/settings-nav-general")["cu"], "page");
    assert_eq!(spoken(&rt, "/settings-nav-chat")["cu"], Value::Null);

    let nodes: Vec<Value> = serde_json::from_str(&rt.a11y_json()).unwrap();
    let group = nodes.iter().find(|node| node["t"] == "Notifications").unwrap();
    assert_eq!((&group["k"], &group["l"]), (&"heading".into(), &2.into()));
    let setting = nodes.iter().find(|n| n["o"] == "switch" && n["t"] == "Project grouping");
    assert_eq!(setting.unwrap()["d"], "Combine matching repositories across environments.");
}

#[test]
fn search_says_which_result_the_arrows_are_on() {
    let mut rt = open("general", WINDOW);
    press(&mut rt, Key::Text("/".into()));
    rt.ime(Ime::Commit("theme".into()));
    wait(&mut rt);
    let lit = |rt: &Runtime<App>| {
        let tree = rt.accessibility_tree();
        let node = |id| &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        let result = node(tree.focus).active_descendant().expect("a result is lit");
        node(result).author_id().map(str::to_owned)
    };
    assert_eq!(lit(&rt).as_deref(), Some("settings-result-theme"));
    press(&mut rt, Key::Down);
    assert_ne!(lit(&rt).as_deref(), Some("settings-result-theme"));

    rt.ime(Ime::Commit("zzz".into()));
    wait(&mut rt);
    let tree = rt.accessibility_tree();
    let mut live = tree.nodes.iter().filter(|(_, node)| node.live().is_some());
    assert!(
        live.any(|(_, node)| { [node.label(), node.value()].contains(&Some("No settings found")) })
    );
}

#[test]
fn every_control_has_a_name_and_is_big_enough_to_hit() {
    let mut faults = Vec::new();
    for section in pages() {
        let rt = open(section, (1440.0, 4000.0));
        // Groups take focus only so that a locked setting can say why. Links stand in a sentence.
        faults.extend(rt.a11y_audit().into_iter().filter_map(|issue| {
            let in_text = issue.role == "link" && issue.rule == A11yAuditRule::SmallTarget;
            (issue.role != "group" && !in_text).then(|| format!("{section}: {issue:?}"))
        }));
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}
