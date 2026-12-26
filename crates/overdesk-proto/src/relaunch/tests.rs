use super::*;

fn args(cmd: &Command) -> Vec<&str> {
    cmd.get_args().map(|a| a.to_str().unwrap()).collect()
}

#[test]
fn a_relaunch_starts_the_same_program_and_a_login_copy_stays_in_the_tray() {
    let exe = Path::new("/opt/overdesk/overdesk");
    let plain = command(exe, false, false);
    assert_eq!(plain.get_program(), exe);
    assert!(args(&plain).is_empty());
    assert_eq!(args(&command(exe, true, false)), [BACKGROUND_ARG]);
    // A path inside a bundle is only special on a Mac.
    let bundled = Path::new("/Applications/Overdesk.app/Contents/MacOS/overdesk");
    assert_eq!(command(bundled, false, false).get_program(), bundled);
}

/// A background start stays in the background through `open` too, which takes the app's arguments after `--args`.
#[test]
fn inside_an_app_bundle_a_relaunch_goes_through_launch_services() {
    let exe = Path::new("/Applications/Overdesk.app/Contents/MacOS/overdesk");
    let cmd = command(exe, false, true);
    assert_eq!(cmd.get_program(), "/usr/bin/open");
    assert_eq!(args(&cmd), ["-n", "/Applications/Overdesk.app"]);
    assert_eq!(
        args(&command(exe, true, true)),
        ["-n", "/Applications/Overdesk.app", "--args", "--background"]
    );
}

/// Nothing is launched here: `open` refuses a bundle that does not exist, and that must not read as started.
#[cfg(target_os = "macos")]
#[test]
fn a_bundle_that_launch_services_refuses_fails_the_relaunch() {
    let exe = Path::new("/nonexistent-overdesk/Gone.app/Contents/MacOS/overdesk");
    let error = run(command(exe, false, true)).unwrap_err();
    assert!(error.to_string().starts_with("open: "), "{error}");
}
