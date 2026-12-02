use super::*;

#[test]
fn packaged_only_when_installed() {
    let local = Path::new(r"C:\Users\Ana\AppData\Local");
    let mac = Path::new("/Users/a/Applications/Overdesk.app/Contents/MacOS/overdesk");
    assert!(is_packaged(mac, None, None));
    assert!(is_packaged(
        Path::new(r"C:\Users\ana\appdata\local\Programs\Overdesk\overdesk.exe"),
        Some(local),
        None
    ));
    assert!(!is_packaged(
        Path::new("/Users/a/src/Overdesk/target/debug/overdesk"),
        None,
        None
    ));
    assert!(!is_packaged(
        Path::new("/Users/a/src/Overdesk/target/release/Overdesk.app/Contents/MacOS/overdesk"),
        None,
        None
    ));
    assert!(!is_packaged(
        Path::new(r"C:\src\target\release\overdesk.exe"),
        Some(local),
        None
    ));
    assert!(!is_packaged(Path::new(r"C:\Tools\overdesk.exe"), Some(local), None));
}

#[test]
fn the_autostart_entry_quotes_the_path() {
    let e = desktop_entry(Path::new(r#"/usr/local/bin/My "Desk" 100%"#)).unwrap();
    assert!(e.contains(r#"Exec="/usr/local/bin/My \\"Desk\\" 100%%""#), "{e}");
    assert!(e.starts_with("[Desktop Entry]\n"));
    assert!(e.contains(" --background\n"), "starts hidden at login: {e}");
}

#[test]
fn the_autostart_entry_escapes_what_a_shell_would_expand_and_refuses_line_breaks() {
    let e = desktop_entry(Path::new(r"/home/a$b/`x`/c\d/o")).unwrap();
    assert!(e.contains(r#"Exec="/home/a\\$b/\\`x\\`/c\\\\d/o""#), "{e}");
    assert!(desktop_entry(Path::new("/tmp/a\nExec=evil")).is_err());
    assert!(desktop_entry(Path::new("/tmp/a\rb")).is_err());
}

#[test]
fn login_paths_are_safe_for_their_formats() {
    assert_eq!(quoted(r"C:\Users\Ana Maria\o.exe"), r#""C:\Users\Ana Maria\o.exe""#);
    assert_eq!(xml_escaped("/A&B/<x>/o"), "/A&amp;B/&lt;x&gt;/o");
}

#[test]
fn linux_installs_and_appimage() {
    let mount = Path::new("/tmp/.mount_OverdeXYZ/usr/bin/overdesk");
    let image = Path::new("/home/a/Apps/Overdesk.AppImage");
    assert!(is_packaged(Path::new("/usr/bin/overdesk"), None, None));
    assert!(is_packaged(Path::new("/opt/Overdesk/overdesk"), None, None));
    assert!(is_packaged(mount, None, Some(image)));
    assert!(!is_packaged(mount, None, None)); // the mount alone proves nothing
    assert!(!is_packaged(mount, None, Some(Path::new("relative.AppImage"))));
    assert!(!is_packaged(
        mount,
        None,
        Some(Path::new("/home/a/src/target/release/Overdesk.AppImage"))
    ));
    assert!(!is_packaged(
        Path::new("/home/a/src/Overdesk/target/debug/overdesk"),
        None,
        None
    ));
    assert_eq!(launch_path(mount, Some(image)), image);
    assert_eq!(launch_path(mount, None), mount);
}
#[test]
fn the_first_packaged_run_turns_login_on_once_and_remembers_it() {
    let store = crate::scratch("login-default").join("new");
    let calls = std::cell::RefCell::new(Vec::new());
    let mut set = |on| {
        calls.borrow_mut().push(on);
        Ok(())
    };
    apply_default_with(&store, false, &mut set);
    assert!(calls.borrow().is_empty(), "a development build never registers");
    assert!(!store.join(MARKER).exists());
    apply_default_with(&store, true, &mut set);
    assert_eq!(*calls.borrow(), [true]);
    assert!(
        store.join(MARKER).exists(),
        "the store is made and the default remembered"
    );
    apply_default_with(&store, true, &mut set);
    assert_eq!(calls.borrow().len(), 1, "turned off later, it stays off");
    let _ = std::fs::remove_dir_all(store.parent().unwrap());
}

#[test]
fn a_failed_registration_is_retried_on_the_next_start() {
    let store = crate::scratch("login-fail");
    apply_default_with(&store, true, &mut |_| Err("denied".into()));
    assert!(!store.join(MARKER).exists());
    // A store that cannot be written costs only the marker: the item stays registered.
    let blocked = store.join("file");
    std::fs::write(&blocked, b"x").unwrap();
    let mut registered = false;
    apply_default_with(&blocked.join("inner"), true, &mut |on| {
        registered = on;
        Ok(())
    });
    assert!(registered);
    assert!(!blocked.join("inner").exists());
    let _ = std::fs::remove_dir_all(&store);
}

#[cfg(not(free_unix))]
#[test]
fn the_login_item_starts_this_program_hidden_in_the_tray() {
    let item = item().unwrap();
    assert_eq!(item.get_app_name(), NAME);
    assert_eq!(item.get_args(), [crate::BACKGROUND_ARG]);
    let exe = std::env::current_exe().unwrap();
    let shown = exe.to_string_lossy();
    #[cfg(target_os = "macos")]
    assert_eq!(item.get_app_path(), xml_escaped(&shown));
    #[cfg(windows)]
    assert_eq!(item.get_app_path(), quoted(&shown));
}

#[cfg(target_os = "macos")]
#[test]
fn open_at_login_reads_whether_the_launch_agent_file_exists() {
    // The crate finds `~/Library/LaunchAgents` through `$HOME`, which cannot change under parallel
    // tests, so the test runs itself in a child process whose home is a scratch folder.
    const HOME: &str = "OVERDESK_LOGIN_TEST_HOME";
    let Some(home) = std::env::var_os(HOME) else {
        let home = crate::scratch("login-home");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "login::tests::open_at_login_reads_whether_the_launch_agent_file_exists",
            ])
            .env(HOME, &home)
            .env("HOME", &home)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&home);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}"); // a name that matched nothing passes too
        return;
    };
    assert_eq!(std::env::var_os("HOME"), Some(home.clone()), "never the real home");
    let agents = PathBuf::from(home).join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents).unwrap();
    let plist = agents.join(format!("{NAME}.plist"));
    assert!(!is_enabled());
    std::fs::write(&plist, b"x").unwrap();
    assert!(is_enabled());
    std::fs::remove_file(&plist).unwrap();
    assert!(!is_enabled());
}

#[test]
fn a_development_build_never_registers_itself_at_login() {
    // The test binary runs from a `target` folder: not an install. Only the judgement is checked, with the
    // inputs `apply_default` reads: calling it for real would register a login item if the judgement erred.
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let exe = std::env::current_exe().unwrap();
    assert!(!is_packaged(&exe, local.as_deref(), appimage.as_deref()), "{exe:?}");
}

#[cfg(not(free_unix))]
#[test]
fn a_failure_shows_as_its_own_sentence() {
    assert_eq!(text(std::io::Error::other("no such program")), "no such program");
    // An item the builder cannot make says why.
    let unnamed = AutoLaunchBuilder::new().build().unwrap_err();
    assert_eq!(text(&unnamed), unnamed.to_string());
    assert!(!text(unnamed).is_empty());
}
