use super::*;
use crate::mac::keymap::code_to_vk;

#[test]
fn every_error_has_its_own_message() {
    let all = [
        MacError::NoListenPermission,
        MacError::NoPostPermission,
        MacError::TapCreateFailed,
        MacError::SourceCreateFailed,
    ];
    let texts: std::collections::HashSet<_> = all.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), all.len());
    assert!(MacError::NoListenPermission.to_string().contains("Input Monitoring"));
    assert!(MacError::NoPostPermission.to_string().contains("Accessibility"));
}

#[test]
fn the_key_map_follows_the_keyboard_type_in_use() {
    let _flag = crate::mac::keymap::tests::ansi();
    // SAFETY: plain queries, as in `detect_keyboard_layout`.
    let iso = unsafe { KBGetLayoutType(i16::from(LMGetKbdType())) } == KEYBOARD_ISO;
    detect_keyboard_layout();
    // HID 0x35 is the grave key: virtual key 0x32 on ANSI, 0x0A (the section key's place) on ISO.
    assert_eq!(code_to_vk(0x35), Some(if iso { 0x0A } else { 0x32 }));
    crate::mac::keymap::set_iso_keyboard(false);
}
