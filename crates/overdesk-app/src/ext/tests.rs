use super::*;
use overdesk_proto::Os;

/// What a [`Host`] sent, in order, from a handle made for the test.
fn sent(act: impl FnOnce(&Host)) -> Vec<Request> {
    let (host, mut rx) = Host::channel();
    act(&host);
    drop(host);
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[test]
fn every_host_call_reaches_the_app_as_its_own_request() {
    let line = StatusLine {
        text: "Ready".into(),
        button: Some(("Go".into(), false)),
    };
    let requests = sent(|h| {
        h.set_status(Some(line.clone()));
        h.set_status(None);
        h.notice("Hello");
        h.show_window();
        h.focus("go");
        h.restart();
        h.set_state(Arc::new(7_u8));
        h.disconnect();
        h.refresh();
        h.exit();
    });
    assert!(matches!(&requests[0], Request::Status(Some(l)) if *l == line));
    assert!(matches!(&requests[1], Request::Status(None)));
    assert!(matches!(&requests[2], Request::Notice(t) if t == "Hello"));
    assert!(matches!(&requests[3], Request::ShowWindow));
    assert!(matches!(&requests[4], Request::Focus(id) if id == "go"));
    assert!(matches!(&requests[5], Request::Restart));
    assert!(matches!(&requests[6], Request::State(Opaque(s)) if s.downcast_ref::<u8>() == Some(&7)));
    assert!(matches!(&requests[7], Request::Disconnect));
    assert!(matches!(&requests[8], Request::Refresh));
    assert!(matches!(&requests[9], Request::Exit));
    assert_eq!(requests.len(), 10);
}

#[test]
fn a_detached_host_swallows_requests_and_so_does_one_whose_app_is_gone() {
    let host = Host::detached();
    host.notice("nobody hears this");
    assert!(host.0.is_closed(), "no app behind it");
    let (host, rx) = Host::channel();
    drop(rx);
    host.restart(); // no panic: the extension may outlive the window
    assert!(host.0.is_closed());
    assert_eq!(format!("{:?}", Opaque(Arc::new(1_u8))), "Opaque");
}

#[test]
fn a_message_of_the_extension_or_a_command_is_wrapped_for_the_app() {
    #[derive(Debug)]
    struct Mine;
    impl ExtMsg for Mine {}
    assert!(matches!(Msg::ext(Mine).0, Message::Ext(m) if (&*m as &dyn Any).is::<Mine>()));
    assert!(matches!(
        Msg::from(Command::Disconnect).0,
        Message::Send(Command::Disconnect)
    ));
}

#[test]
fn an_extension_and_its_screens_do_nothing_until_they_override() {
    struct Bare;
    impl Extension for Bare {}
    impl ProUi for Bare {}
    let state = AppState::new("Me".into(), Os::MacOs);
    let cx = Ctx::new(&state, None, 0.0);
    Bare.startup(Host::detached());
    assert!(Bare.menu().is_empty());
    Bare.on_menu("x");
    Bare.on_button();
    Bare.on_state(&state);
    Bare.on_system_quit();
    assert!(Bare.licensed_to().is_none());
    assert!(Bare.activate().is_none());
    assert!(!Bare.pro());
    assert_eq!(Bare.report(2), crate::free_report(2));
    assert!(Bare.holding().is_none());
    Bare.nudge(overdeskd::Side::Left, true);
    Bare.cancel_move();
    assert!(Bare.ui().is_none());
    assert!(Bare.view(Slot::Page, &cx).is_none());
    Bare.update(&1_u8, &Host::detached());
    assert!(!Bare.connect_text("host"), "nothing reads the text");
}

#[test]
fn the_gesture_choices_are_handed_out_once() {
    let state = AppState::new("Me".into(), Os::MacOs);
    let plain = Ctx::new(&state, None, 0.5);
    assert!(!plain.has_gestures());
    assert_eq!(plain.phase, 0.5);
    let kept: Arc<dyn Any + Send + Sync> = Arc::new(3_u8);
    let cx = Ctx::new(&state, Some(&*kept), 0.0).with_gestures(iced::widget::text("g").into());
    assert!(cx.has_gestures());
    assert_eq!(cx.ext.and_then(|e| e.downcast_ref::<u8>()), Some(&3));
    let first = cx.gestures();
    let second = cx.gestures(); // a spacer: taken already
    assert!(cx.gestures.take().is_none());
    drop((first, second));
}
