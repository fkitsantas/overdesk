use super::*;

#[test]
fn windows_11_starts_at_build_22000() {
    assert_eq!(windows_name(26_100), "Windows 11 (build 26100)");
    assert_eq!(windows_name(22_000), "Windows 11 (build 22000)");
    assert_eq!(windows_name(19_045), "Windows 10 (build 19045)");
}

#[test]
fn the_pretty_name_loses_its_quotes_and_missing_means_none() {
    let file = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\n";
    assert_eq!(pretty_name(file).as_deref(), Some("Ubuntu 24.04.1 LTS"));
    assert_eq!(pretty_name("PRETTY_NAME=Arch Linux\n").as_deref(), Some("Arch Linux"));
    assert_eq!(pretty_name("NAME=x\n"), None);
    assert_eq!(pretty_name("PRETTY_NAME=\"\"\n"), None);
}

#[test]
fn this_computer_has_a_version_string() {
    let v = os_version();
    assert!(!v.is_empty() && !v.contains('\0'), "{v:?}");
    #[cfg(target_os = "macos")]
    assert!(v.starts_with("macOS 1") || v.starts_with("macOS 2"), "{v}");
}

#[test]
fn a_system_that_will_not_say_is_named_by_its_os_alone() {
    assert_eq!(or_os_name(None), std::env::consts::OS);
    assert_eq!(or_os_name(Some("macOS 15.2".into())), "macOS 15.2");
}

#[test]
fn the_sysctl_answer_is_used_only_when_it_is_good_text() {
    assert_eq!(mac_name(0, b"15.2\0").as_deref(), Some("macOS 15.2"));
    assert_eq!(mac_name(1, b"15.2\0"), None, "a failed call");
    assert_eq!(mac_name(0, b"\0"), None, "nothing written");
    assert_eq!(mac_name(0, b""), None);
    assert_eq!(mac_name(0, &[0xff, 0xfe]), None, "not UTF-8");
}
