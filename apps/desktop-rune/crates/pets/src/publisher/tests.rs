use super::*;

#[test]
fn fallback_reads_a_brief_once_and_stops_on_click() {
    let mut app = App::default();
    let tx = &mut Tx::default();
    let fake = rune_speech::FakeSpeech::new();
    app.insert(Publisher {
        brief: Some("brief".into()),
        system_voice: Some(rune_speech::Speech::fake(&fake)),
        ..Publisher::default()
    });
    app.insert(Talk::default());
    let line = Bubble { id: "line".into(), text: "Morning!".into(), kind: Kind::Brief, from: None };
    speak(&mut app, tx, "home:pet", &line);
    assert_eq!(fake.spoken().len(), 1);
    talk::act(&mut app, tx, Action::Click);
    assert_eq!(fake.stop_count(), 1);
    speak(&mut app, tx, "home:pet", &line);
    assert_eq!(fake.spoken().len(), 1);
}

#[test]
fn only_the_answer_to_a_spoken_question_reads_its_first_paragraph() {
    let mut app = App::default();
    let tx = &mut Tx::default();
    let dir = std::env::temp_dir().join(format!("pets-speak-{}", std::process::id()));
    t3_prefs::register_in(&mut app, &dir);
    client::update(&mut app, tx, |settings| {
        settings.pets_speak_replies = true;
        settings.read_aloud.provider = ReadAloudProvider::System;
    });
    let fake = rune_speech::FakeSpeech::new();
    app.insert(Publisher {
        system_voice: Some(rune_speech::Speech::fake(&fake)),
        ..Publisher::default()
    });
    app.insert(Talk::default());
    let line = Bubble {
        id: "line".into(),
        text: "First line.\nSecond line.\n\nMore.".into(),
        kind: Kind::Message { answers: true, read: false },
        from: None,
    };
    for spoken in [false, true] {
        app.get_mut::<Talk>().asked =
            Some(Asked { key: "home:pet".into(), at: Timestamp(10), after: None, spoken });
        speak(&mut app, tx, "home:pet", &line);
        speak(&mut app, tx, "home:pet", &line);
        assert_eq!(fake.spoken().len(), usize::from(spoken));
    }
    assert_eq!(fake.spoken()[0].text, "First line. Second line.");
    assert!(fake.finish_active());
    release_finished_voice(&mut app);
    assert!(app.get::<Publisher>().system_voice.is_none());
    t3_prefs::flush(&app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn losing_bot_access_silences_the_pet() {
    let mut app = App::default();
    let fake = rune_speech::FakeSpeech::new();
    let voice = rune_speech::Speech::fake(&fake);
    voice.speak("Morning!", &rune_speech::SpeechOptions::default());
    let dir = std::env::temp_dir().join(format!("pets-no-bots-{}", std::process::id()));
    t3_prefs::register_in(&mut app, &dir);
    client::update(&mut app, &mut Tx::default(), |settings| settings.desktop_pets_enabled = true);
    app.insert(Publisher { system_voice: Some(voice), ..Publisher::default() });
    app.insert(Talk::default());
    bots::register(&mut app);
    let home = t3_core::EnvironmentId::from("unsupported");
    bots::set_fixture(
        &mut app,
        &home,
        serde_json::json!([{"id":"pet","threadId":"chat"}]),
        serde_json::json!([]),
    );
    assert!(current(&app, "unsupported:pet", "chat"));
    assert!(!current(&app, "unsupported:pet", "other"));
    app.get_mut::<Talk>().transcript = Some("private".into());
    app.emit(&mut Tx::default(), t3_settings_connections::PermissionsChanged(home));
    assert!(bots::entries(&app).is_empty());
    assert!(!current(&app, "unsupported:pet", "chat"));
    assert!(app.get::<Talk>().transcript.is_none());
    assert_eq!(fake.stop_count(), 1);
    t3_prefs::flush(&app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_brief_waits_for_the_person_then_stays_until_dismissed() {
    let mut publisher = Publisher::default();
    let away = || Some(Duration::from_secs(120));
    let back = || Some(Duration::from_secs(5));
    let mut changes = Vec::new();
    let mut now = Timestamp(1000);
    assert!(!publisher.present("run", now, away, &mut changes));
    if cfg!(target_os = "linux") {
        now = changes.pop().unwrap();
        assert!(!publisher.present("run", now, away, &mut changes));
    }
    assert_eq!(changes.pop(), Some(now.plus(20_000)));
    now = now.plus(20_000);
    if cfg!(target_os = "linux") {
        assert!(!publisher.present("run", now, back, &mut changes));
        now = changes.pop().unwrap();
    }
    assert!(publisher.present("run", now, back, &mut changes));
    publisher.brief = Some("run".into());
    assert!(publisher.present("run", now.plus(150_000), away, &mut changes));
    assert!(changes.is_empty());
}
