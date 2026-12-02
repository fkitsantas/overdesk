use super::*;
use crate::keymap_check;
use overdesk_proto::PAGE_CONSUMER;

/// The ISO flag is process-wide: tests that read or set it hold this, and start from ANSI.
pub(crate) static ISO_FLAG: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds the ISO flag for a test and sets it to ANSI.
pub(crate) fn ansi() -> std::sync::MutexGuard<'static, ()> {
    let guard = ISO_FLAG.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    set_iso_keyboard(false);
    guard
}

#[test]
fn the_iso_flag_swaps_the_two_keys_in_both_directions() {
    let _flag = ansi();
    assert_eq!((code_to_vk(0x35), vk_to_code(0x32)), (Some(0x32), Some(0x35)));
    set_iso_keyboard(true);
    assert_eq!((code_to_vk(0x35), vk_to_code(0x0A)), (Some(0x0A), Some(0x35)));
    assert_eq!((code_to_vk(0x64), vk_to_code(0x32)), (Some(0x32), Some(0x64)));
    set_iso_keyboard(false);
}

#[test]
fn tables_are_bijective() {
    let _flag = ansi();
    keymap_check::bijective(KEYS, vk_to_code, code_to_vk);
    keymap_check::basics_covered(code_to_vk);
}

#[test]
fn apple_specific_keys() {
    let _flag = ansi();
    assert_eq!(vk_to_code(0x00), Some(0x04)); // kVK_ANSI_A -> A
    assert_eq!(vk_to_code(0x37), Some(0xE3)); // Command -> left GUI
    assert_eq!(vk_to_code(0x36), Some(0xE7)); // right Command -> right GUI
    assert_eq!(vk_to_code(0x3A), Some(0xE2)); // Option -> left Alt
    assert_eq!(vk_to_code(0x3F), Some(PAGE_APPLE_TOP_CASE | 0x03)); // Fn / Globe
    assert_eq!(vk_to_code(0x33), Some(0x2A)); // Delete -> Backspace
    assert_eq!(vk_to_code(0x75), Some(0x4C)); // Forward Delete
    assert_eq!(vk_to_code(0x0A), Some(0x64)); // ISO section key
}

#[test]
fn iso_keyboards_swap_section_and_grave() {
    assert_eq!(iso_swapped(0x0A, false), 0x0A);
    assert_eq!(iso_swapped(0x0A, true), 0x32);
    assert_eq!(iso_swapped(0x32, true), 0x0A);
    assert_eq!(iso_swapped(0x00, true), 0x00);
    // Through the table: ANSI says 0x32 is Grave; ISO says the key left of 1 (0x0A) is.
    let grave = KEYS.iter().find(|k| k.0 == 0x32).map(|k| k.1);
    assert_eq!(grave, Some(0x35));
    assert_eq!(KEYS.iter().find(|k| k.0 == iso_swapped(0x0A, true)).map(|k| k.1), grave);
}

#[test]
fn pc_insert_lands_on_mac_help() {
    assert_eq!(code_to_vk(0x49), Some(0x72));
}

#[test]
fn unknown_codes_are_none() {
    assert_eq!(vk_to_code(0xFFFF), None);
    assert_eq!(code_to_vk(PAGE_CONSUMER | 0x04), None);
}
