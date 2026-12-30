use super::*;

#[test]
fn a_watch_skips_the_first_frame_and_waits_for_changes_to_settle() {
    let mut watch = Watch::default();
    let now = Instant::now();
    let mut check = |at, key: &str, shade| {
        watch.observe(key.into(), vec![shade; 640], now + Duration::from_secs(at))
    };
    assert_eq!(check(0, "a", 0), (false, false));
    assert_eq!(check(3, "a", 0), (false, false));
    assert_eq!(check(6, "b", 0), (true, false));
    assert_eq!(check(9, "b", 200), (false, false));
    assert_eq!(check(12, "b", 201), (false, true));
    assert_eq!(check(15, "b", 250), (false, false));
    assert_eq!(check(18, "b", 250), (false, false));
    assert_eq!(check(57, "b", 250), (false, true));
    assert_eq!(check(120, "b", 250), (false, false));
}

#[test]
fn a_picture_is_a_bounded_jpeg_for_the_existing_attachment_rpc() {
    let frame = Frame::new(2400, 120, vec![255; 2400 * 120 * 4], None).unwrap();
    assert_eq!((frame.width, frame.height), (1920, 96));
    let image = frame.image().unwrap();
    let data = image["dataUrl"].as_str().unwrap().strip_prefix("data:image/jpeg;base64,").unwrap();
    let bytes = BASE64_STANDARD.decode(data).unwrap();
    assert!(bytes.starts_with(&[0xff, 0xd8]));
    assert_eq!(image["sizeBytes"], bytes.len());
}

#[test]
fn a_server_without_bots_cannot_start_or_resume_a_watch() {
    let mut app = App::default();
    bots::register(&mut app);
    app.insert(publisher::Publisher::default());
    app.insert(Screen::default());
    let request =
        ScreenRequest { key: "old:pet".into(), thread: "chat".into(), display: [0, 0, 100, 100] };
    start(&mut app, request.clone());
    look(&mut app, request);
    assert!(app.get::<Screen>().target.is_none());
    assert!(!watching(&app));
    listen(&mut app, "old:pet");
    assert!(app.get::<Screen>().voice.is_none());
    let stale = Target {
        key: "old:pet".into(),
        bot: "pet".into(),
        thread: ThreadRef { environment: "old".into(), thread: "chat".into() },
        display: [0, 0, 100, 100],
        connection: 1,
        cancelled: Arc::default(),
    };
    app.get_mut::<Screen>().target = Some(stale.clone());
    app.get_mut::<Screen>().watch = Some(Watch::default());
    app.get_mut::<Screen>().voice = Some(json!({"type":"image"}));
    sync(&mut app, None);
    assert!(app.get::<Screen>().voice.is_none());
    assert!(stale.cancelled.load(Ordering::Acquire));
    assert!(!watching(&app));
    assert!(!stale.current(&app));
}

#[test]
fn a_watch_on_another_desktop_is_not_consent_here() {
    let mut app = App::default();
    app.insert(Screen::default());
    let entry = Entry {
        environment: "remote".into(),
        bot: crate::wire::Bot {
            id: "bot".into(),
            screen_watch: Some(json!({"since":"2026-01-01T00:00:00Z"})),
            ..Default::default()
        },
    };
    sync(&mut app, Some(&entry));
    assert!(!watching(&app));
    listen(&mut app, &entry.key());
    assert!(app.get::<Screen>().target.is_none());
}

#[test]
fn watch_stays_on_the_pets_display_and_stops_on_a_replacement_session() {
    let left = [-1920, 0, 1920, 1080];
    assert!(on_display([-1, 1079], left));
    assert!(!on_display([0, 500], left));
    assert!(!on_display([-500, 1080], left));
    let mut watch = Watch::default();
    assert!(watch.same_session(None));
    assert!(watch.same_session(Some("first")));
    assert!(!watch.confirmed());
    watch.acknowledged = Some("first".into());
    assert!(watch.confirmed());
    assert!(watch.same_session(Some("first")));
    assert!(!watch.same_session(Some("second")));
    assert!(!watch.same_session(None));
}
