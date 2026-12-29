use super::*;
use std::path::PathBuf;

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
    // Gone by the next login: the opened disk image, and the copy macOS runs a downloaded app from.
    for temporary in [
        "/Volumes/Overdesk/Overdesk.app/Contents/MacOS/overdesk",
        "/private/var/folders/ab/T/AppTranslocation/0F-1/d/Overdesk.app/Contents/MacOS/overdesk",
    ] {
        assert!(!is_packaged(Path::new(temporary), None, None), "{temporary}");
    }
}

#[test]
fn an_autostart_entry_the_desktop_switched_off_is_off() {
    let ours = desktop_entry(Path::new("/usr/bin/overdesk")).unwrap();
    assert!(starts(&ours));
    for off in [
        "Hidden=true",
        "X-GNOME-Autostart-enabled=false",
        "X-MATE-Autostart-enabled = false",
    ] {
        assert!(!starts(&format!("{ours}{off}\n")), "{off}");
    }
    assert!(starts(&format!("{ours}Hidden=false\nX-GNOME-Autostart-enabled=true\n")));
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
fn the_windows_run_value_is_quoted() {
    assert_eq!(quoted(r"C:\Users\Ana Maria\o.exe"), r#""C:\Users\Ana Maria\o.exe""#);
}

#[test]
fn the_launch_agent_is_what_earlier_versions_wrote() {
    let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
  <key>Label</key>
  <string>org.overdesk.Overdesk</string>
  <key>AssociatedBundleIdentifiers</key>
  <array></array>
  <key>ProgramArguments</key>
  <array><string>/Users/a &amp; &lt;b&gt;/o</string><string>--background</string></array>
  <key>RunAtLoad</key>
  <true/>
  </dict>
</plist>"#;
    assert_eq!(launch_agent(Path::new("/Users/a & <b>/o")), expected);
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
    let here = Path::new("/Applications/Overdesk.app/Contents/MacOS/overdesk");
    apply_default_with(&store, here, &|_| false, &mut set);
    assert_eq!(*calls.borrow(), [true]);
    assert!(
        store.join(MARKER).exists(),
        "the store is made and the default remembered"
    );
    apply_default_with(&store, here, &|_| false, &mut set);
    apply_default_with(&store, here, &|_| true, &mut set);
    assert_eq!(
        calls.borrow().len(),
        1,
        "turned off later, it stays off; on, it is right as it is"
    );
    let _ = std::fs::remove_dir_all(store.parent().unwrap());
}

#[test]
fn an_app_that_moved_is_registered_again_only_while_the_setting_is_on() {
    let store = crate::scratch("login-moved");
    std::fs::create_dir_all(&store).unwrap();
    // Written by a version that did not note the path, which may have registered one that is gone.
    std::fs::write(store.join(MARKER), b"").unwrap();
    let calls = std::cell::RefCell::new(Vec::new());
    let start = |at: &str, on: bool, works: bool| {
        apply_default_with(&store, Path::new(at), &|_| on, &mut |to| {
            calls.borrow_mut().push((at.to_owned(), to));
            if works { Ok(()) } else { Err("denied".into()) }
        });
        std::mem::take(&mut *calls.borrow_mut())
    };
    assert_eq!(start("/a", false, true), [], "off stays off, wherever the app is");
    assert_eq!(start("/b", false, true), []);
    assert_eq!(start("/a", true, false), [("/a".to_owned(), true)]);
    assert_eq!(
        start("/a", true, true),
        [("/a".to_owned(), true)],
        "tried again after a failure"
    );
    assert_eq!(start("/a", true, true), [], "once");
    let _ = std::fs::remove_dir_all(&store);
}

#[test]
fn a_failed_registration_is_retried_on_the_next_start() {
    let store = crate::scratch("login-fail");
    let here = Path::new("/Applications/Overdesk.app/Contents/MacOS/overdesk");
    apply_default_with(&store, here, &|_| false, &mut |_| Err("denied".into()));
    assert!(!store.join(MARKER).exists());
    // A store that cannot be written costs only the marker: the item stays registered.
    let blocked = store.join("file");
    std::fs::write(&blocked, b"x").unwrap();
    let mut registered = false;
    apply_default_with(&blocked.join("inner"), here, &|_| false, &mut |on| {
        registered = on;
        Ok(())
    });
    assert!(registered);
    assert!(!blocked.join("inner").exists());
    let _ = std::fs::remove_dir_all(&store);
}

#[cfg(windows)]
#[test]
fn the_login_item_starts_this_program_hidden_in_the_tray() {
    let item = item().unwrap();
    assert_eq!(item.get_app_name(), NAME);
    assert_eq!(item.get_args(), [crate::BACKGROUND_ARG]);
    let exe = std::env::current_exe().unwrap();
    let shown = exe.to_string_lossy();
    assert_eq!(item.get_app_path(), quoted(&shown));
}

#[cfg(target_os = "macos")]
#[test]
fn open_at_login_reads_the_launch_agent() {
    // `~/Library/LaunchAgents` is found through `$HOME`, which cannot change under parallel
    // tests, so the test runs itself in a child process whose home is a scratch folder.
    const HOME: &str = "OVERDESK_LOGIN_TEST_HOME";
    let Some(home) = std::env::var_os(HOME) else {
        let home = crate::scratch("login-home");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "login::tests::open_at_login_reads_the_launch_agent"])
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
    let here = Path::new("/Users/a & b/Overdesk.app/Contents/MacOS/overdesk");
    assert!(!is_enabled() && !stale(here), "off: nothing to put right");
    std::fs::write(&plist, b"x").unwrap();
    assert!(is_enabled() && stale(here));
    std::fs::write(
        &plist,
        "<array><string>/Users/a &amp; b/Overdesk.app/Contents/MacOS/overdesk</string><string>--background</string></array>",
    )
    .unwrap();
    assert!(is_enabled() && !stale(here), "right as it is, so never written again");
    std::fs::remove_file(&plist).unwrap();
    assert!(!is_enabled());
    // Turning it on and off writes and removes that file, making the folder of a new account.
    std::fs::remove_dir(&agents).unwrap();
    set(true).unwrap();
    let exe = overdesk_proto::current_exe().unwrap();
    assert_eq!(std::fs::read_to_string(&plist).unwrap(), launch_agent(&exe));
    assert!(is_enabled() && !stale(&exe));
    set(false).unwrap();
    assert!(!plist.exists());
    set(false).unwrap(); // already off
}

#[test]
fn a_development_build_never_registers_itself_at_login() {
    // The test binary runs from a `target` folder: not an install. Only the judgement is checked, with the
    // inputs `apply_default` reads: calling it for real would register a login item if the judgement erred.
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let exe = std::env::current_exe().unwrap();
    let appimage = overdesk_proto::running_appimage(&exe);
    assert!(!is_packaged(&exe, local.as_deref(), appimage.as_deref()), "{exe:?}");
}

#[cfg(windows)]
#[test]
fn a_failure_shows_as_its_own_sentence() {
    assert_eq!(text(std::io::Error::other("no such program")), "no such program");
    // An item the builder cannot make says why.
    let unnamed = AutoLaunchBuilder::new().build().unwrap_err();
    assert_eq!(text(&unnamed), unnamed.to_string());
    assert!(!text(unnamed).is_empty());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn off_a_mac_the_login_item_is_stale_whenever_it_is_on() {
    assert_eq!(stale(Path::new("/anywhere/overdesk")), is_enabled());
}
