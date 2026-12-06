use super::*;
use crate::Message;
use iced_test::simulator;
use overdeskd::Mode;

/// What pressing the text `label` in `view` sends, in order.
fn pressed(view: impl Into<Element<'static, Message>>, label: &str) -> Vec<Message> {
    let mut ui = simulator(view);
    ui.click(label).expect("the label is on screen");
    ui.into_messages().collect()
}

#[test]
fn a_pressed_button_sends_its_message_and_a_disabled_one_sends_nothing() {
    let sent = pressed(big("Go").on_press(Message::Retry), "Go");
    assert!(matches!(sent.as_slice(), [Message::Retry]));
    let off = pressed(small("Go").on_press_maybe(None), "Go");
    assert!(off.is_empty(), "a disabled button is inert");
    let wide = pressed(wide("Wide").on_press(Message::Quit), "Wide");
    assert!(matches!(wide.as_slice(), [Message::Quit]));
}

#[test]
fn a_button_with_a_look_and_an_id_still_presses() {
    let b = big("Styled")
        .id("styled")
        .padding(4)
        .style(style::primary)
        .on_press(Message::Quit);
    assert!(matches!(pressed(b, "Styled").as_slice(), [Message::Quit]));
}

#[test]
fn cancel_ends_the_attempt() {
    let sent = pressed(cancel(big("Cancel")), "Cancel");
    assert!(matches!(sent.as_slice(), [Message::Send(Command::Disconnect)]));
}

#[test]
fn a_banner_shows_its_text_and_dismiss_sends_what_it_was_given() {
    let view = banner("Saved your settings", Message::DismissNotice);
    let mut ui = simulator(view);
    assert!(ui.find("Saved your settings").is_ok());
    ui.click("Dismiss").expect("Dismiss is on screen");
    assert!(matches!(
        ui.into_messages().collect::<Vec<_>>().as_slice(),
        [Message::DismissNotice]
    ));
    let read = crate::a11y::reading(
        banner("Saved your settings", Message::DismissNotice),
        iced::Size::new(400.0, 100.0),
    );
    assert!(
        read.iter().any(|i| i.label == "Dismiss: Saved your settings"),
        "names its notice"
    );
}

#[test]
fn titles_and_subtitles_show_their_words() {
    let view: Element<'_, Message> = iced::widget::column![title("Hello"), subtitle("Underneath")].into();
    let mut ui = simulator(view);
    assert!(ui.find("Hello").is_ok());
    assert!(ui.find("Underneath").is_ok());
}

#[test]
fn a_device_row_shows_its_name_with_or_without_an_os() {
    for os in [Some(Os::MacOs), None] {
        let view: Element<'_, Message> = named(os, text("Ada's PC"));
        assert!(simulator(view).find("Ada's PC").is_ok());
    }
    let bare: Element<'_, Message> = marked(None, "", text("Nameless"));
    assert!(simulator(bare).find("Nameless").is_ok());
    let row: Element<'_, Message> = row_fx(text("Row"), None);
    assert!(simulator(row).find("Row").is_ok());
}

#[test]
fn every_os_is_named_for_people() {
    let words: Vec<_> = [Os::MacOs, Os::Windows, Os::Linux, Os::Android].map(os_word).into();
    assert_eq!(words, ["macOS", "Windows", "Linux", "Android TV"]);
}

#[test]
fn the_status_line_says_where_the_cursor_is_in_each_mode() {
    let lines = |mode| status_lines("Mac", "Ada", mode, "Ctrl+Esc");
    assert_eq!(
        lines(Mode::Local),
        (
            "Cursor is on Mac".to_string(),
            "Move the cursor across the screen edge to use Ada.".to_string()
        )
    );
    assert_eq!(
        lines(Mode::Driving),
        (
            "Cursor is on Ada".to_string(),
            "Press Ctrl+Esc to take back control at any time.".to_string()
        )
    );
    assert_eq!(
        lines(Mode::Driven),
        (
            "Ada is using Mac".to_string(),
            "Move this computer's mouse to take control back.".to_string()
        )
    );
}

#[test]
fn bold_is_semibold_and_muted_text_takes_the_themes_muted_ink() {
    assert_eq!(bold().weight, font::Weight::Semibold);
    let theme = style::theme(iced::theme::Mode::Light);
    assert_eq!(muted(&theme).color, Some(style::muted(&theme)));
}

#[test]
fn the_forget_question_puts_its_focus_id_on_cancel_not_on_forget() {
    use crate::motion::tests::focus_ids;
    let id = |s: String| Some(iced::advanced::widget::Id::from(s));
    let row = |confirming| forget_row("PC", confirming, peer(1), [1u8, 2, 3]);
    assert_eq!(
        focus_ids(row(true)),
        [None, id(forget_cancel_id(&peer(1)))],
        "Forget, then Cancel carrying the id"
    );
    assert_eq!(focus_ids(row(false)), [id(forget_id(&peer(1)))]);
}

fn peer(n: u8) -> PeerId {
    PeerId([n; 16])
}

#[test]
fn a_forget_goes_from_asked_to_sent_to_said_or_fails_unsaid_and_a_question_can_be_cancelled() {
    let mut f = Forget::default();
    assert_eq!(
        (f.asking(), f.cancel(), f.confirm(Some("A".into()))),
        (None, None, None)
    );
    f = Forget::Asking(peer(1));
    assert_eq!(f.cancel(), Some(peer(1)));
    assert_eq!(f, Forget::Idle);
    f = Forget::Asking(peer(1));
    assert_eq!(
        f.confirm(None),
        Some(peer(1)),
        "an unlisted device is still forgotten, but never said"
    );
    assert_eq!(f, Forget::Idle);
    f = Forget::Asking(peer(1));
    f.confirm(Some("A".into()));
    assert_eq!(f, Forget::Sent(peer(1), "A".into()));
    f.settle(|_| true, false);
    assert_eq!(f, Forget::Sent(peer(1), "A".into()), "still listed: still waiting");
    f.settle(|_| false, false);
    assert_eq!((f.said(), f.asking()), (Some("A"), None));
    // A failure notice with the device still listed ends it unsaid; a device gone wins over a notice.
    f = Forget::Sent(peer(1), "A".into());
    f.settle(|_| true, true);
    assert_eq!(f, Forget::Idle, "a fresh notice with the device still listed");
    f = Forget::Sent(peer(1), "A".into());
    f.settle(|_| false, true);
    assert_eq!(f.said(), Some("A"), "gone wins over a notice");
    f = Forget::Asking(peer(1));
    f.settle(|_| true, true);
    assert_eq!(f.asking(), Some(peer(1)), "a notice does not end a question");
    f.settle(|_| false, false);
    assert_eq!(f, Forget::Idle);
}

#[test]
fn looking_away_ends_what_was_sent_or_said_but_not_a_question() {
    let mut f = Forget::Asking(peer(1));
    f.dismiss();
    f.clear_said();
    assert_eq!(f.asking(), Some(peer(1)));
    for mut f in [Forget::Sent(peer(1), "A".into()), Forget::Said("A".into())] {
        f.dismiss();
        assert_eq!(f, Forget::Idle);
    }
    let mut sent = Forget::Sent(peer(1), "A".into());
    sent.clear_said();
    assert!(matches!(sent, Forget::Sent(..)), "a list change leaves a sent one");
    let mut said = Forget::Said("A".into());
    said.clear_said();
    assert_eq!(said, Forget::Idle);
}

#[test]
fn two_devices_have_two_cancel_ids() {
    assert_ne!(forget_cancel_id(&peer(1)), forget_cancel_id(&peer(2)));
    assert_ne!(forget_cancel_id(&peer(1)), forget_id(&peer(1)));
}
