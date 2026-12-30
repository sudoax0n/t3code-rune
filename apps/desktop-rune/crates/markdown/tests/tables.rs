use rune::{Env, Runtime};
use t3_core::App;

const WIDE: &str = "| Language | Typing | Memory | Speed | Released |
| --- | --- | --- | --- | --- |
| Rust | Static and strong | Ownership and borrowing | Very fast | 2015 |";
const NARROW: &str = "| PR | CI |\n| --- | --- |\n| 1 | Passed |";

fn drawn(message: String) -> Runtime<App> {
    let mut app = App::default();
    t3_markdown::register(&mut app);
    app.insert(message);
    let mut rt = Runtime::new(
        app,
        |app, cx| t3_markdown::markdown(app, cx, "message", app.get::<String>(), false, None),
        (400.0, 300.0),
        Env::default(),
    );
    wait(&mut rt);
    rt
}

fn wait(rt: &mut Runtime<App>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

/// Where each element with this key or role is, and how solid.
fn all(rt: &Runtime<App>, name: &str) -> Vec<([f32; 4], f32)> {
    let named =
        rt.elements().into_iter().filter(|el| el.key.as_deref() == Some(name) || el.role == name);
    named.map(|el| (el.rect, el.opacity)).collect()
}

#[test]
fn a_wide_table_scrolls_by_its_own_bar() {
    let mut rt = drawn(format!("{WIDE}\n\nThen\n\n{WIDE}"));
    assert!(all(&rt, "scroll-bar").iter().all(|(_, solid)| *solid < 0.01), "hidden at rest");

    let [_, y, _, h] = all(&rt, "table")[0].0;
    rt.pointer_move(60.0, y + h / 2.0);
    wait(&mut rt);
    let bars = all(&rt, "scroll-bar");
    assert!(bars[0].1 > 0.99 && bars[1].1 < 0.01, "only under the pointer: {bars:?}");

    let [x, y, w, h] = all(&rt, "thumb")[0].0;
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 400.0, y);
    rt.pointer_up(x + 400.0, y);
    wait(&mut rt);
    let tables = all(&rt, "table");
    let [x, _, w, _] = tables[0].0;
    assert!((x + w - 400.0).abs() < 1.0, "its last column is in view: {x} {w}");
    assert_eq!(tables[1].0[0], 0.0, "the other table stays");
}

#[test]
fn a_table_that_fits_has_no_bar() {
    let mut rt = drawn(NARROW.to_owned());
    rt.pointer_move(60.0, 40.0);
    wait(&mut rt);
    assert_eq!(all(&rt, "thumb")[0].0[2], 0.0);
}
