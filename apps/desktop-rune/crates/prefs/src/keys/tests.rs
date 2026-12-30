use super::*;

#[cfg(not(target_os = "macos"))]
fn app() -> App {
    let mut app = App::default();
    register(&mut app);
    app
}

/// Ctrl held as this platform's build reports it.
#[cfg(not(target_os = "macos"))]
fn ctrl(key: Key, shift: bool) -> KeyEvent {
    use rune::Mods;

    KeyEvent { key, mods: Mods { cmd: true, ctrl: true, shift, ..Mods::NONE } }
}

#[cfg(not(target_os = "macos"))]
fn command(app: &App, event: &KeyEvent) -> Option<String> {
    command_for(app, event, &Tx::default()).map(|command| command.to_string())
}

#[test]
#[cfg(not(target_os = "macos"))]
fn number_jumps_leave_editors_and_terminals_alone() {
    let mut app = app();
    let jump = ctrl(Key::Command('1'), false);
    let tx = Tx { text_focused: true, ..Tx::default() };
    when(&mut app, "threadTabs", |_, _| true);
    assert_eq!(command_for(&app, &jump, &tx), None);
    when(&mut app, "sidebarJumpHints", |_, _| true);
    assert_eq!(command_for(&app, &jump, &tx), None);
    when(&mut app, "terminalFocus", |_, _| true);
    assert_eq!(command(&app, &jump), None);
    when(&mut app, "modelPickerOpen", |_, _| true);
    assert_eq!(command_for(&app, &jump, &tx).as_deref(), Some("modelPicker.jump.1"));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn holding_for_sidebar_hints_yields_to_the_model_picker() {
    let mut app = app();
    let jump = ctrl(Key::Command('1'), false);
    when(&mut app, "threadTabs", |_, _| true);
    assert_eq!(command(&app, &jump).as_deref(), Some("tabs.jump.1"));
    when(&mut app, "sidebarJumpHints", |_, _| true);
    assert_eq!(command(&app, &jump).as_deref(), Some("thread.jump.1"));
    assert!(label(&app, "thread.jump.1").is_some());
    when(&mut app, "modelPickerOpen", |_, _| true);
    assert_eq!(command(&app, &jump).as_deref(), Some("modelPicker.jump.1"));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn conditions_pick_between_rules_on_the_same_keys() {
    let mut app = app();
    let new = ctrl(Key::Command('n'), false);
    assert_eq!(command(&app, &new).as_deref(), Some("chat.new"));
    when(&mut app, "terminalFocus", |_, _| true);
    assert_eq!(command(&app, &ctrl(Key::Command('n'), true)).as_deref(), Some("terminal.new"));
}

/// Control+J stays with the app, or nothing on the keyboard would hide the terminal.
#[test]
#[cfg(not(target_os = "macos"))]
fn a_shell_gets_every_control_key_but_the_one_that_hides_it() {
    let mut app = app();
    for name in ["terminalFocus", "terminalOpen", "threadTabs", "rightPanelOpen", "isDesktop"] {
        when(&mut app, name, |_, _| true);
    }
    for key in ('a'..='z').chain("0123456789[]\\/-=;',.`".chars()).filter(|key| *key != 'j') {
        let found = command(&app, &ctrl(Key::Command(key), false));
        assert_eq!(found, None, "Control+{key}");
    }
    for (key, does) in [('o', "split"), ('d', "splitVertical"), ('n', "new"), ('w', "close")] {
        let found = command(&app, &ctrl(Key::Command(key), true));
        assert_eq!(found, Some(format!("terminal.{does}")), "Control+Shift+{key}");
    }
}

#[test]
fn a_shortcut_someone_chose_stays_even_where_a_shell_wants_the_key() {
    let own = parsed(&[("ctrl+d", "terminal.split", "terminalFocus")]).remove(0);
    assert_eq!(beside_shells(&own), [own]);
    let label = |platform| {
        chord_in(&defaults(), "terminal.close", platform).map(|chord| chord.label_on(platform))
    };
    assert_eq!(label(KeyPlatform::Mac).as_deref(), Some("⌘W"));
    assert_eq!(label(KeyPlatform::Linux).as_deref(), Some("Ctrl+Shift+W"));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn mod_enter_needs_shift_where_it_is_the_send_key() {
    let mut app = app();
    when(&mut app, "composerFocus", |_, _| true);
    when(&mut app, "turnRunning", |_, _| true);
    let (plain, shifted) = (ctrl(Key::Enter, false), ctrl(Key::Enter, true));
    assert_eq!(command(&app, &plain).as_deref(), Some("composer.sendAlternate"));
    when(&mut app, "composerRequiresModifier", |_, _| true);
    assert_eq!(command(&app, &plain), None);
    assert_eq!(command(&app, &shifted).as_deref(), Some("composer.sendAlternate"));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn guards_and_suspension_leave_the_key_alone() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let mut app = app();
    app.command("commandPalette.toggle", |_, _| {
        RUNS.fetch_add(1, Ordering::Relaxed);
    });
    let palette = ctrl(Key::Command('k'), false);
    assert!(on_key(&mut app, &palette, &mut Tx::default()));
    only_when(&mut app, "commandPalette.toggle", |_, _| false);
    assert!(!on_key(&mut app, &palette, &mut Tx::default()));
    only_when(&mut app, "commandPalette.toggle", |_, _| true);
    suspend(&mut app, |_, _| true);
    assert!(!on_key(&mut app, &palette, &mut Tx::default()));
    assert_eq!(RUNS.load(Ordering::Relaxed), 1);
}

#[test]
fn a_label_is_the_rule_that_can_apply_on_the_platform() {
    let on = |command, platform| {
        chord_in(&defaults(), command, platform).map(|chord| chord.label_on(platform))
    };
    assert_eq!(on("commandPalette.toggle", KeyPlatform::Mac).as_deref(), Some("⌘K"));
    assert_eq!(on("commandPalette.toggle", KeyPlatform::Linux).as_deref(), Some("Ctrl+K"));
    assert_ne!(on("terminal.next", KeyPlatform::Mac), on("terminal.next", KeyPlatform::Linux));
    assert_eq!(on("rightPanel.new", KeyPlatform::Linux).as_deref(), Some("Ctrl+T"));
    assert_eq!(on("chat.citeSelection", KeyPlatform::Linux), None);
}

#[test]
fn a_later_rule_takes_the_keys_from_an_earlier_label() {
    let rule = |keys, command: &str| Binding {
        command: command.into(),
        chord: Chord::parse(keys).unwrap(),
        when: None,
    };
    let rules = [rule("mod+k", "a"), rule("mod+l", "a"), rule("ctrl+l", "b")];
    let find = |platform| chord_in(&rules, "a", platform).and_then(|chord| wire_text(&chord));
    assert_eq!(find(KeyPlatform::Linux).as_deref(), Some("mod+k"));
    assert_eq!(find(KeyPlatform::Mac).as_deref(), Some("mod+l"));
}

#[test]
fn server_rules_read_except_unreadable_ones_and_escape_to_stop() {
    let shortcut = |key: &str| {
        json!({"key": key, "metaKey": false, "ctrlKey": false, "shiftKey": true,
            "altKey": false, "modKey": true})
    };
    let rules = json!([
        {"command": "a", "shortcut": shortcut("arrowup")},
        {"command": "b", "shortcut": shortcut("+")},
        {"command": "c", "shortcut": shortcut("k"), "whenAst": {"type": "from-the-future"}},
        {"command": "d", "shortcut": shortcut(" ")},
        {"command": "thread.stop", "shortcut": shortcut("escape")},
    ]);
    let texts: Vec<_> = bindings_from_wire(Some(&rules))
        .iter()
        .map(|rule| (rule.command.to_string(), wire_text(&rule.chord).unwrap()))
        .collect();
    let expected = [("a", "mod+shift+arrowup"), ("b", "mod+shift++"), ("d", "mod+shift+space")];
    assert_eq!(texts, expected.map(|(command, keys)| (command.to_owned(), keys.to_owned())));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn a_recorded_key_is_the_shortcut_that_matches_it() {
    let tx = Tx::default();
    let event = ctrl(Key::Command('k'), true);
    let chord = recorded(&event, &tx).unwrap();
    assert_eq!(wire_text(&chord).as_deref(), Some("mod+shift+k"));
    assert!(chord.matches_tx(&event, &tx));
}

#[test]
fn assigned_recent_shortcuts_take_precedence_over_window_tabs() {
    let platform = KeyPlatform::current();
    let normal = with_window_shortcuts(&defaults());
    let recent = parsed(&[
        ("ctrl+tab", "thread.recent.next", ""),
        ("ctrl+shift+tab", "thread.recent.previous", ""),
    ]);
    let assigned = with_window_shortcuts(&recent);
    for (rule, tab) in recent.iter().zip(["tabs.next", "tabs.previous"]) {
        assert_eq!(chord_in(&normal, tab, platform), Some(rule.chord));
        assert_eq!(chord_in(&assigned, &rule.command, platform), Some(rule.chord));
        assert_eq!(chord_in(&assigned, tab, platform), None);
    }
}
