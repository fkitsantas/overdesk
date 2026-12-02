use objc2_foundation::NSArray;

use super::*;

/// Makes `pb` offer exactly `types`.
fn declare(pb: &NSPasteboard, types: &[&str]) {
    let names: Vec<_> = types.iter().map(|t| NSString::from_str(t)).collect();
    // SAFETY: with no owner, the types are only declared, never provided lazily, so nothing is called back.
    unsafe { pb.declareTypes_owner(&NSArray::from_retained_slice(&names), None) };
}

/// Runs `check` on a pasteboard of its own that offers `types`, so the user's clipboard is never touched.
fn with_types(types: &[&str], check: impl FnOnce(&NSPasteboard)) {
    let _one = crate::clipboard_lock();
    objc2::rc::autoreleasepool(|_| {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        declare(&pb, types);
        check(&pb);
    });
}

#[test]
fn every_marker_makes_a_pasteboard_private() {
    for marker in MARKERS {
        with_types(&["public.utf8-plain-text", marker], |pb| {
            assert!(is_marked(pb), "{marker}");
        });
    }
}

#[test]
fn plain_text_and_an_empty_pasteboard_are_not_private() {
    with_types(&["public.utf8-plain-text", "public.html"], |pb| assert!(!is_marked(pb)));
    with_types(&[], |pb| assert!(!is_marked(pb)));
}

#[test]
fn the_change_count_moves_when_a_pasteboard_is_written() {
    with_types(&[], |pb| {
        let before = pb.changeCount();
        declare(pb, &["public.html"]);
        assert_ne!(pb.changeCount(), before);
    });
    // The general pasteboard's counter is a plain read, steady while nobody copies.
    let first = clipboard_change_count();
    assert!(clipboard_change_count() >= first);
}
