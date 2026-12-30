//! The list as someone uses it, in a field inside a popover.

use rune::{AppSpec, Env, Mods, Runtime};
use t3_ui::Popover;

use super::*;

const SIZE: (f32, f32) = (600.0, 500.0);

#[derive(Default)]
struct Draft {
    text: TextEdit,
    /// Keys the list left alone.
    keys: Vec<Key>,
    changed: usize,
}

fn scope() -> Scope {
    Scope::project(&"here".into(), "p", true, &["#".to_owned(), "?".to_owned()]).unwrap()
}

fn draft(app: &mut App) -> &mut Draft {
    app.get_mut::<Draft>()
}

/// An open popover with a field in it, and what the host answers to an empty search.
fn window() -> Runtime<App> {
    let app = rune::App::new(AppSpec::new("Field", SIZE, App::default, |app: &App, cx| {
        let place = el().size(20.0, 20.0).absolute(40.0, 40.0);
        let place = Popover::new("form").width(300.0).build(app, place, || {
            let edit = &app.get::<Draft>().text;
            let area = t3_ui::text_area(edit, "Comment", 3, 6).autofocus();
            Field { key: "field".into(), edit, area, scope: Some(scope()), above: false }.build(
                app,
                |app| Some(&mut draft(app).text),
                |app| draft(app).changed += 1,
                |app, event: &KeyEvent, _| {
                    draft(app).keys.push(event.key.clone());
                    event.key == Key::Escape
                },
            )
        });
        app.compose(el().w_full().h_full().child(place), cx)
    }));
    let mut rt = app.headless_runtime(SIZE, Env::default());
    t3_ui::register(&mut rt.state);
    t3_prefs::register_in(
        &mut rt.state,
        &std::env::temp_dir().join(format!("suggest-{}", std::process::id())),
    );
    rt.state.insert(Suggestions::default());
    rt.state.insert(Draft::default());
    let person = |login: &str, name: &str| json!({ "login": login, "name": name });
    let issue = |number: u64, kind: &str, title: &str| {
        json!({ "reference": format!("#{number}"), "number": number, "kind": kind,
            "title": title, "state": "open" })
    };
    let offers = json!({
        "authors": [person("ada", "Ada Byron"), person("bob", "Zo\u{eb} B"), person("zed", "")],
        "references": [
            issue(12, "issue", "Uploads stop"),
            issue(7, "change-request", "Retry 12 times"),
            issue(70, "issue", "Dark mode"),
        ],
    });
    for sigil in ['@', '#'] {
        let offers = serde_json::from_value(offers.clone()).unwrap();
        let answer = Answer { offers: Some(offers), asking: false, at: Instant::now() };
        let question = scope().question(sigil, "");
        rt.state.get::<Suggestions>().answers.borrow_mut().insert(question, answer);
    }
    rt.update(|app, tx| t3_ui::open(app, tx, "form"));
    frames(&mut rt);
    rt
}

fn frames(rt: &mut Runtime<App>) {
    (0..30).for_each(|_| _ = rt.frame(1.0 / 60.0));
}

fn press(rt: &mut Runtime<App>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::NONE });
    frames(rt);
}

fn write(rt: &mut Runtime<App>, text: &str) {
    text.chars().for_each(|c| press(rt, Key::Text(c.to_string())));
}

/// The rows of the list, from the top.
fn rows(rt: &Runtime<App>) -> Vec<String> {
    let mut rows: Vec<_> = rt.elements().into_iter().filter(|it| it.role == "option").collect();
    rows.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
    let name = |key: String| key.trim_start_matches("field-suggestion-").to_owned();
    rows.into_iter().filter_map(|row| row.key.map(name)).collect()
}

fn text(rt: &Runtime<App>) -> &str {
    &rt.state.get::<Draft>().text.text
}

#[test]
fn preview_reads_unsaved_text_and_preserves_the_draft() {
    let app = rune::App::new(AppSpec::new("Editor", SIZE, App::default, |app: &App, cx| {
        let edit = app.get::<Editing>();
        let area = t3_ui::text_area(&edit.text, "Comment", 3, 6).autofocus();
        let field = Field { key: "edit".into(), edit: &edit.text, area, scope: None, above: false };
        let editor = field.editor(
            app,
            edit.preview,
            false,
            |app| Some(app.get_mut::<Editing>()),
            |body| el().key(format!("preview-{body}")),
            |_, _, _| false,
        );
        app.compose(el().w_full().h_full().child(editor), cx)
    }));
    let mut rt = app.headless_runtime(SIZE, Env::default());
    t3_ui::register(&mut rt.state);
    rt.state.insert(Editing::new("**one**".into()));
    frames(&mut rt);
    write(&mut rt, " two");
    let draft = rt.state.get::<Editing>().text.text.clone();
    assert_eq!(draft, "**one** two");
    rt.click("segment1");
    frames(&mut rt);
    assert!(rt.elements().iter().any(|it| it.key.as_deref() == Some("preview-**one** two")));
    rt.click("segment0");
    frames(&mut rt);
    assert!(!rt.state.get::<Editing>().preview);
    assert_eq!(rt.state.get::<Editing>().text.text, draft);
}

#[test]
fn the_keyboard_picks_a_person_and_leaves_other_keys_to_the_field() {
    let mut rt = window();
    write(&mut rt, "cc @");
    assert_eq!(rows(&rt), ["@ada", "@bob", "@zed"]);
    write(&mut rt, "zoe");
    assert_eq!(rows(&rt), ["@bob"], "names match without their accents");
    (0..3).for_each(|_| press(&mut rt, Key::Backspace));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    assert_eq!((text(&rt), rt.state.get::<Draft>().changed), ("cc @zed ", 1));
    assert!(rows(&rt).is_empty());

    write(&mut rt, "@a");
    rt.state.get_mut::<Draft>().keys.clear();
    press(&mut rt, Key::Escape);
    assert!(rows(&rt).is_empty() && rt.state.get::<Draft>().keys.is_empty());
    assert!(t3_ui::is_open(&rt.state, "form"), "Escape only puts the list away");
    write(&mut rt, "d");
    assert_eq!(rows(&rt), ["@ada"], "typing brings it back");
    press(&mut rt, Key::Escape);
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.get::<Draft>().keys.last(), Some(&Key::Escape));
}

#[test]
fn a_press_picks_a_number_and_keeps_the_field() {
    let mut rt = window();
    write(&mut rt, "Fixes #7");
    assert_eq!(rows(&rt), ["#7", "#70"]);
    write(&mut rt, "0");
    assert_eq!(rows(&rt), ["#70"]);
    press(&mut rt, Key::Backspace);
    rt.click("field-suggestion-#70");
    frames(&mut rt);
    assert_eq!(text(&rt), "Fixes #70 ");
    assert!(t3_ui::is_open(&rt.state, "form"));
    write(&mut rt, "now");
    assert_eq!(text(&rt), "Fixes #70 now");
    write(&mut rt, " !1");
    assert!(rows(&rt).is_empty(), "this host does not complete it");
}

#[test]
fn retyping_the_same_search_does_not_revive_an_old_timer_or_reply() {
    let mut rt = window();
    write(&mut rt, "@a");
    let pending = |rt: &Runtime<App>| state(&rt.state).wanted.borrow().as_ref().unwrap().1.clone();
    let first = pending(&rt);
    assert_eq!(first.input["query"], "a");
    frames(&mut rt);
    assert!(state(&rt.state).current(&first), "redrawing keeps the timer");
    press(&mut rt, Key::Backspace);
    assert!(!state(&rt.state).current(&first), "the unfiltered list is cached");
    write(&mut rt, "a");
    let second = pending(&rt);
    assert!(!state(&rt.state).current(&first));
    assert!(state(&rt.state).current(&second));
    press(&mut rt, Key::Escape);
    assert!(!state(&rt.state).current(&second));
}

#[test]
fn a_search_shows_what_is_known_until_it_answers() {
    let rt = window();
    let trigger = |query: &str| Trigger { sigil: '@', query: query.to_owned(), range: 0..0 };
    let shown = |query| {
        let shown = shown(&rt.state, &scope(), &trigger(query));
        (shown.offers.iter().map(Offer::token).collect::<Vec<_>>(), shown.waiting, shown.failed)
    };
    assert_eq!(shown("ad"), (vec!["@ada".to_owned()], true, false));
    let answer = Answer { offers: None, asking: false, at: Instant::now() };
    let question = scope().question('@', "ad");
    rt.state.get::<Suggestions>().answers.borrow_mut().insert(question, answer);
    assert_eq!(shown("ad"), (vec!["@ada".to_owned()], false, true));
}
