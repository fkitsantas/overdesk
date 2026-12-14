use super::*;

#[test]
fn the_bsds_announce_linux_on_the_wire() {
    for (name, os) in [
        ("macos", Os::MacOs),
        ("windows", Os::Windows),
        ("linux", Os::Linux),
        ("freebsd", Os::Linux),
        ("openbsd", Os::Linux),
    ] {
        assert_eq!(os_of(name), os, "{name}");
    }
}

#[test]
fn store_dir_prefers_the_override_and_never_falls_back_to_a_shared_folder() {
    let dir = |o: Option<&str>, h: Option<&str>| store_dir_from(Os::Linux, o.map(Into::into), h.map(Into::into), &[]);
    assert_eq!(dir(Some("/x"), Some("/home/a")), Some(PathBuf::from("/x")));
    assert_eq!(dir(None, Some("/home/a")), Some(PathBuf::from("/home/a/.overdesk")));
    assert_eq!(dir(None, None), None);
    assert_eq!(dir(Some(""), Some("")), None, "empty variables count as unset");
}

#[test]
fn an_older_windows_store_is_kept_until_the_new_one_exists() {
    let root = crate::testing::scratch("env");
    let (new, old) = (root.join("new"), root.join("old"));
    std::fs::create_dir_all(&old).unwrap();
    assert_eq!(
        prefer_existing_old(new.clone(), [old.clone()]),
        new,
        "an unrelated folder of that name is not adopted"
    );
    std::fs::write(old.join("cert.der"), b"x").unwrap();
    assert_eq!(prefer_existing_old(new.clone(), [old.clone()]), old);
    std::fs::create_dir_all(&new).unwrap();
    assert_eq!(
        prefer_existing_old(new.clone(), [old]),
        new,
        "the new one wins once it exists"
    );
    assert_eq!(prefer_existing_old(new.clone(), []), new);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn each_os_keeps_its_store_in_its_own_place() {
    let at = |os, old: Option<&str>| store_dir_from(os, None, Some("/h".into()), &[old.map(Into::into)]);
    assert_eq!(
        at(Os::MacOs, None),
        Some(PathBuf::from("/h/Library/Application Support/Overdesk"))
    );
    assert_eq!(at(Os::Windows, None), Some(PathBuf::from("/h/Overdesk Data")));
    assert_eq!(
        at(Os::Windows, Some("")),
        Some(PathBuf::from("/h/Overdesk Data")),
        "empty old home is unset"
    );
    assert_eq!(at(Os::Android, None), Some(PathBuf::from("/h/.overdesk")));
}

#[test]
fn windows_adopts_the_older_folder_that_holds_an_identity() {
    let root = crate::testing::scratch("env-old");
    std::fs::create_dir_all(root.join("Overdesk")).unwrap();
    std::fs::write(root.join("Overdesk/cert.der"), b"x").unwrap();
    let got = store_dir_from(
        Os::Windows,
        None,
        Some("/nowhere/localappdata".into()),
        &[Some("/nowhere/appdata".into()), Some(root.clone().into())],
    );
    assert_eq!(got, Some(root.join("Overdesk")));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_escape_chord_and_the_no_home_sentence_name_what_to_do() {
    assert_eq!(escape_chord(Os::MacOs), "Ctrl+Option+Cmd+Esc");
    for os in [Os::Windows, Os::Linux, Os::Android] {
        assert_eq!(escape_chord(os), "Ctrl+Alt+Win+Esc");
    }
    assert!(NoHome.to_string().contains("Set OVERDESK_HOME"));
}

#[test]
fn the_store_folder_for_callers_that_need_one_is_the_one_found() {
    assert_eq!(store_dir(), try_store_dir().expect("the test runs with a home folder"));
}
