use super::*;
use Desktop::{Gnome, Kde, Mac, Other, Windows};

#[test]
fn each_receiver_lists_only_shortcuts_it_has() {
    let has = |r: Desktop, a| r.actions().contains(&a);
    assert!(has(Windows, GestureAction::Minimize) && !has(Gnome, GestureAction::Minimize));
    assert!(has(Gnome, GestureAction::ShowApps) && !has(Kde, GestureAction::ShowApps));
    assert!(has(Kde, GestureAction::PresentWindows) && has(Kde, GestureAction::ShowDesktop));
    assert!(!has(Gnome, GestureAction::ShowDesktop));
    // Any other desktop: only what every desktop shares.
    assert_eq!(
        Other.actions(),
        [
            GestureAction::SwitchApps,
            GestureAction::Back,
            GestureAction::Forward,
            GestureAction::CloseTab,
            GestureAction::Nothing
        ]
    );
    assert_eq!(GestureAction::Overview.chord(Gnome), Some(&[0xE3][..]), "bare Super");
    assert_eq!(GestureAction::NextDesktop.chord(Gnome), Some(&[0xE3, 0x4E][..]));
    assert_eq!(GestureAction::NextDesktop.chord(Kde), Some(&[0xE0, 0xE3, 0x4F][..]));
    assert_eq!(GestureAction::Overview.chord(Mac), Some(&[0xE0, 0x52][..]));
    assert_eq!(GestureAction::Back.chord(Mac), Some(&[0xE3, 0x2F][..]));
}

#[test]
fn the_desktop_is_read_from_xdg_current_desktop() {
    assert_eq!(Desktop::from_desktop("ubuntu:GNOME"), Gnome);
    assert_eq!(Desktop::from_desktop("KDE"), Kde);
    assert_eq!(Desktop::from_desktop("gnome"), Gnome);
    assert_eq!(Desktop::from_desktop("XFCE"), Other);
    assert_eq!(Desktop::from_desktop(""), Other);
    assert_eq!(Desktop::from_desktop("X-GNOMEISH"), Other);
}

#[test]
fn every_action_has_a_unique_id_a_label_and_ends_in_a_non_modifier() {
    let ids: std::collections::BTreeSet<_> = GestureAction::ALL.iter().map(|a| a.id()).collect();
    assert_eq!(ids.len(), GestureAction::ALL.len());
    for a in GestureAction::ALL {
        assert_eq!(GestureAction::from_id(a.id()), Some(a));
        for r in [Windows, Mac, Gnome, Kde, Other] {
            assert!(!a.label(r).is_empty());
            // Bare Windows key / Super: the Start menu and the GNOME overview are modifier-only.
            let bare = matches!((a, r), (GestureAction::StartMenu | GestureAction::Overview, _))
                && a.chord(r).is_some_and(|c| c == [0xE3]);
            if let Some(last) = a.chord(r).and_then(|c| c.last()).filter(|_| !bare) {
                assert!(!(0xE0..=0xE7).contains(last), "{a:?} on {r:?} must end on a real key");
            }
        }
    }
    assert_eq!(GestureAction::from_id("launch-missiles"), None);
    assert_eq!(GestureAction::StartMenu.chord(Windows), Some(&[0xE3][..]));
    assert_eq!(GestureAction::SnapRight.chord(Windows), Some(&[0xE3, 0x4F][..]));
    assert_eq!(GestureAction::CloseTab.chord(Windows), Some(&[0xE0, 0x1A][..]));
    assert_eq!(GestureAction::Maximize.chord(Gnome), None);
}
