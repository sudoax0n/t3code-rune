use rune::{Env, Runtime};
use t3_core::{App, ThreadRef, intent::RunShellCommand};

#[test]
fn run_targets_only_a_real_shell_fence() {
    for prefix in ["", "    indented\n    second\n\n"] {
        let mut app = App::default();
        t3_markdown::register(&mut app);
        let thread = ThreadRef { environment: "remote".into(), thread: "chat".into() };
        app.insert(thread.clone());
        app.insert(Vec::<(ThreadRef, String)>::new());
        app.on::<RunShellCommand>(|app, _, run| {
            app.get_mut::<Vec<(ThreadRef, String)>>()
                .push((run.thread.clone(), run.command.clone()));
        });
        let text = format!(
            "{prefix}<pre><code class=\"language-bash\">echo html</code></pre>\n\n```bash\necho fence\n```"
        );
        app.insert(text);
        let mut rt = Runtime::new(
            app,
            |app, cx| {
                t3_markdown::reply(
                    app,
                    cx,
                    "reply",
                    app.get::<String>(),
                    false,
                    app.get::<ThreadRef>(),
                    None,
                )
            },
            (560.0, 600.0),
            Env::default(),
        );
        rt.frame(0.0);
        let buttons: Vec<_> =
            rt.elements().into_iter().filter(|el| el.key.as_deref() == Some("run")).collect();
        assert_eq!(buttons.len(), 1);
        let [x, y, w, h] = buttons[0].rect;
        let (x, y) = (x + w / 2.0, y + h / 2.0);
        rt.pointer_move(x, y);
        rt.frame(0.2);
        let commands = |app: &App| app.get::<Vec<(ThreadRef, String)>>().clone();
        assert!(commands(&rt.state).is_empty());
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert_eq!(commands(&rt.state), [(thread, "echo fence".to_owned())], "{prefix:?}");
    }
}
