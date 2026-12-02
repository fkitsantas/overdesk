use super::*;

#[test]
fn a_finished_activation_keeps_the_email_and_a_failed_one_the_reason() {
    let mut form = Activation::default();
    form.finish(Err("no Pro".into()));
    assert!(matches!(&form, Activation::Failed(e) if e == "no Pro"));
    form.finish(Ok("k@example.org".into()));
    assert!(matches!(&form, Activation::Activated(e) if e == "k@example.org"));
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

/// An edition whose browser page is not https, so starting it opens nothing.
fn edition() -> Edition {
    Edition {
        licensed_to: None,
        activate: || crate::ActivationStart {
            url: "http://activate.invalid/x".into(),
            code: "AB12-CD34".into(),
            done: Box::pin(std::future::pending()),
        },
        pro: || true,
        report: crate::free_report,
    }
}

#[test]
fn the_form_starts_closed_on_the_right_and_keeps_a_paired_devices_saved_side_until_one_is_picked() {
    let mut form = AddressForm::new();
    assert!(!form.open && form.address.is_empty() && form.lan_ip.is_none());
    assert_eq!(form.side, Side::Right);
    assert_eq!(form.paired_side(), None, "nothing picked: the saved side stays");
    form.side = Side::Left;
    form.picked = true;
    assert_eq!(form.paired_side(), Some(Side::Left));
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
fn starting_activation_waits_with_the_code_and_says_when_the_browser_would_not_open() {
    let mut form = Activation::default();
    let _task = form.start(&edition());
    match &form {
        Activation::Waiting { code, note, .. } => {
            assert_eq!(code, "AB12-CD34");
            assert_eq!(
                note.as_deref(),
                Some("Couldn't open the browser. Open http://activate.invalid/x to activate.")
            );
        }
        _ => panic!("expected to be waiting"),
    }
    form.cancel();
    assert!(matches!(form, Activation::Idle), "cancelling a wait goes back to idle");
}
