use super::*;
use crate::testing::edition;
use crate::{Extension, Screen};

#[test]
fn a_finished_activation_is_activated_and_a_failed_one_keeps_the_reason() {
    let mut form = Activation::default();
    form.finish(Err("no Pro".into()));
    assert!(matches!(&form, Activation::Failed(e) if e == "no Pro"));
    form.finish(Ok("k@example.org".into()));
    assert!(matches!(&form, Activation::Activated));
}

#[test]
fn cancelling_stops_only_a_wait() {
    let mut form = Activation::Failed("x".into());
    form.cancel();
    assert!(
        matches!(form, Activation::Failed(_)),
        "an error stays until the next attempt"
    );
}

#[test]
fn the_form_starts_closed_and_empty() {
    let form = AddressForm::new();
    assert!(!form.open && form.address.is_empty() && form.lan_ip.is_none() && !form.declined);
}

#[test]
fn the_fallback_opens_and_closes() {
    let mut form = AddressForm::new();
    form.toggle();
    assert!(form.open);
    form.toggle();
    assert!(!form.open);
}

#[test]
fn the_typed_address_is_a_target_only_when_it_can_be_dialed() {
    let mut form = AddressForm::new();
    assert_eq!(form.target(), None, "empty");
    form.address = "not an address".into();
    assert_eq!(form.target(), None);
    form.address = " 192.168.1.50 ".into();
    assert_eq!(form.target().map(|a| *a.ip()), Some(Ipv4Addr::new(192, 168, 1, 50)));
    form.address = "10.0.0.2:77".into();
    assert_eq!(form.target().map(|a| a.port()), Some(77));
}

#[test]
fn starting_activation_waits_and_keeps_the_link_for_a_browser_that_would_not_open() {
    let mut form = Activation::default();
    let _task = form.start(edition().activate().unwrap());
    match &form {
        Activation::Waiting { link, copied, .. } => {
            assert_eq!(link, "http://activate.invalid/x");
            assert!(!copied);
        }
        _ => panic!("expected to be waiting"),
    }
    form.copied();
    assert!(matches!(form, Activation::Waiting { copied: true, .. }));
    form.cancel();
    assert!(matches!(form, Activation::Idle), "cancelling a wait goes back to idle");
}

#[test]
fn an_activation_that_could_not_start_opens_nothing_and_shows_no_wait() {
    let mut form = Activation::default();
    let _task = form.start(crate::ActivationStart {
        url: String::new(),
        done: Box::pin(async { Err("no keychain".into()) }),
    });
    assert!(matches!(form, Activation::Idle), "no page and no Waiting row");
}

#[test]
fn copying_while_not_waiting_changes_nothing() {
    let mut form = Activation::Idle;
    form.copied();
    assert!(matches!(form, Activation::Idle));
}

/// A setup file in a scratch folder, and the import form pointing at it.
fn imported(text: &str) -> (ImportForm, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("synergy.conf");
    std::fs::write(&file, text).unwrap();
    let form = ImportForm {
        path: format!(" \"{}\" ", file.display()),
        said: String::new(),
    };
    (form, dir)
}

const SETUP: &str = "section: screens\n me:\n STUDIO:\n third:\nend\nsection: links\n me:\n  up = studio\nend\n";

/// An import from the button to the command, with the read done in place of the blocking pool.
fn run(form: &mut ImportForm, desk: &DeskView, me: &str, moves: &mut Moves) -> Option<Command> {
    let path = form.request(desk)?;
    form.finish(desk, me, read_file(&path), moves)
}

#[test]
fn an_import_arranges_the_other_computer_on_the_side_the_file_gives_and_says_what_it_left_out() {
    let state = crate::tests::desk_state(Some(true));
    let desk = state.desk.as_ref().unwrap();
    let (mut form, _dir) = imported(SETUP);
    let command = run(&mut form, desk, "me", &mut Moves::default());
    let Some(Command::Arrange { placement, .. }) = command else {
        panic!("nothing to send: {}", form.said)
    };
    assert_eq!(placement.side, Side::Above);
    assert_eq!(form.said, "Matched me and Studio. Ignored: third.");
}

#[test]
fn an_import_that_cannot_be_used_sends_nothing_and_says_why() {
    let state = crate::tests::desk_state(Some(true));
    let desk = state.desk.as_ref().unwrap();
    let mut moves = Moves::default();
    let (mut form, _dir) = imported(SETUP);
    assert!(run(&mut form, desk, "someone else", &mut moves).is_none());
    assert_eq!(form.said, "No screen in the file has the name of this computer.");
    form.path = "/no/such/overdesk-setup".into();
    assert!(run(&mut form, desk, "me", &mut moves).is_none());
    assert!(form.said.starts_with("The file could not be read"), "{}", form.said);
    assert!(
        !form.said.contains("not a file"),
        "a missing file says why: {}",
        form.said
    );
    form.path = std::env::temp_dir().display().to_string();
    assert!(run(&mut form, desk, "me", &mut moves).is_none());
    assert_eq!(form.said, "The file could not be read: it is not a file.");
    let (mut bad, _dir) = imported("nonsense");
    assert!(run(&mut bad, desk, "me", &mut moves).is_none());
    assert_eq!(bad.said, "Line 1 is not in the format of a setup file.");
    let alone = crate::tests::desk_state(None);
    assert!(run(&mut form, alone.desk.as_ref().unwrap(), "me", &mut moves).is_none());
    assert_eq!(form.said, "There is no other computer on the desk yet.");
    form.path = " \"\" ".into();
    assert!(run(&mut form, desk, "me", &mut moves).is_none());
    assert_eq!(form.said, "Type the path of the setup file first.");
}

#[test]
fn the_import_button_reads_the_file_off_the_window_thread_and_arranges_when_it_arrives() {
    let (mut app, mut commands) = crate::testing::running("form-import");
    let Screen::Running { state, .. } = &mut app.screen else {
        unreachable!("the test app is running")
    };
    state.desk = crate::tests::desk_state(Some(true)).desk;
    state.name = "me".into();
    let (form, dir) = imported(SETUP);
    app.import = form;
    // The file appears only once the button has returned, so a read made by the button itself finds none.
    let file = dir.path().join("synergy.conf");
    std::fs::remove_file(&file).unwrap();
    let ran = crate::testing::run_with(|| {
        let read = app.apply(Message::Import);
        std::fs::write(&file, SETUP).unwrap();
        read
    });
    assert!(
        crate::testing::sent(&mut commands).is_empty(),
        "nothing is read by the button itself"
    );
    let [read @ Message::ImportRead(..)] = &ran.messages[..] else {
        panic!("no read was started")
    };
    let typed = std::mem::replace(&mut app.import.path, "another".into());
    let _ = app.apply(read.clone());
    assert!(
        crate::testing::sent(&mut commands).is_empty(),
        "the field changed meanwhile"
    );
    app.import.path = typed;
    let _ = app.apply(read.clone());
    assert!(matches!(
        crate::testing::sent(&mut commands)[..],
        [Command::Arrange { .. }]
    ));
}
