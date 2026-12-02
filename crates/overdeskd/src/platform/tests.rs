use super::*;

/// A platform that overrides nothing but the two required methods.
struct Bare;
impl Clipboard for Bare {}
impl Platform for Bare {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: Inject) {}
}

#[test]
fn a_bare_platform_touches_nothing_and_says_so() {
    let p = Bare;
    assert_eq!(p.clipboard_text(), None);
    assert!(!p.clipboard_is_private());
    p.set_clipboard_text("x");
    assert_eq!(p.clipboard_text(), None, "the default clipboard keeps nothing");
    p.set_clipboard_image(1, 1, vec![0; 4]);
    assert_eq!(p.clipboard_image(), None);
    p.set_clipboard_files(&[PathBuf::from("a")]);
    assert_eq!(p.clipboard_files(), None);
    assert!(p.watch_clipboard(Box::new(|| {})).is_none());
    assert_eq!(p.clipboard_change_count(), None);
    assert!(p.monitors().is_empty());
    assert_eq!((p.display_size(), p.device_name()), (None, None));
    p.set_move_filter(None);
    p.set_neighbours(None);
    assert_eq!(p.key_text(4, true, true), None);
    p.sync_key_state();
}

#[tokio::test]
async fn a_bare_platform_captures_nothing_and_the_stream_ends() {
    assert!(Bare.capture().recv().await.is_none());
}
