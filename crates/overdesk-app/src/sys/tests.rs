use super::*;

#[cfg(unix)]
#[test]
fn a_long_store_path_still_gets_a_socket_path_that_fits() {
    let short = std::path::Path::new("/tmp/store");
    assert_eq!(endpoint(short), short.join("overdesk.sock"));
    let long = std::path::PathBuf::from(format!("/tmp/{}", "d".repeat(120)));
    let path = endpoint(&long);
    assert!(path.as_os_str().len() < 104, "{path:?}");
    assert!(path.file_name().unwrap().to_str().unwrap().starts_with("overdesk"));
    assert!(
        path.starts_with("/tmp") || std::env::var_os("XDG_RUNTIME_DIR").is_some(),
        "{path:?}"
    );
}

#[cfg(unix)]
#[test]
fn the_tmp_folder_is_made_private_and_a_foreign_or_loose_one_is_refused() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let base = crate::scratch("priv");
    let uid = std::fs::metadata(&base).unwrap().uid();
    let dir = base.join("overdesk-x");
    private_folder(&dir, uid).unwrap();
    assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    private_folder(&dir, uid).expect("an existing private folder is fine");
    assert!(private_folder(&dir, uid + 1).is_err(), "someone else's folder");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(private_folder(&dir, uid).is_err(), "a folder others can enter");
    let link = base.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert!(private_folder(&link, uid).is_err(), "a link");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn an_address_may_leave_out_the_port() {
    assert_eq!(
        parse_address(" 10.0.0.2:7 "),
        Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 7))
    );
    assert_eq!(
        parse_address("10.0.0.2"),
        Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), PORT))
    );
    assert_eq!(parse_address("my-mac.local"), None);
    assert_eq!(parse_address("[2001:db8::5]"), None, "IPv4 only");
    assert_eq!(parse_address("[2001:db8::5]:24801"), None);
    assert_eq!(parse_address("2001:db8::5"), None);
    assert_eq!(parse_address(""), None);
}

#[test]
fn each_start_failure_has_its_own_sentence_without_the_raw_error() {
    let detail = "raw-os-detail";
    let errors = [
        StartError::Bind(detail.into()),
        StartError::Store(detail.into()),
        StartError::Layout(detail.into()),
        StartError::Input(native::StartError::PermissionDenied),
        StartError::Input(native::StartError::Capture(detail.into())),
    ];
    let texts: Vec<_> = errors.iter().map(start_error_text).collect();
    for (i, text) in texts.iter().enumerate() {
        assert!(!text.contains(detail), "{text}");
        assert!(!texts[..i].contains(text), "two failures read the same: {text}");
    }
    assert!(
        texts[0].contains(&PORT.to_string()),
        "the port in use is named: {}",
        texts[0]
    );
}

#[test]
fn a_device_name_is_cleaned_and_never_empty() {
    assert_eq!(clean_name("Ada\u{202e}'s\nMac\u{0}"), "Ada'sMac");
    assert_eq!(clean_name(&"x".repeat(500)).chars().count(), 64);
    assert_eq!(mid(&clean_name("")), "this computer", "lower-case inside a sentence");
    assert_eq!(mid("Office PC"), "Office PC");
    assert_eq!(clean_name(""), "This computer");
    assert_eq!(clean_name("\u{202e}\n \u{200b}"), "This computer");
}

#[test]
fn a_second_copy_does_not_get_the_lock() {
    let dir = crate::scratch("lock");
    let (first, second) = (std::sync::OnceLock::new(), std::sync::OnceLock::new());
    assert!(lock_in(&dir, &first));
    assert!(first.get().is_some(), "held for the life of the process");
    assert!(
        !lock_in(&dir, &second),
        "a second try in the same process is refused too"
    );
    assert!(second.get().is_none());
    let other = std::fs::File::open(dir.join("overdesk.lock")).unwrap();
    assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_first_run_creates_the_folder_and_lock_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::scratch("lock-mode").join("new");
    open_lock(&dir).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&dir), mode(&dir.join("overdesk.lock"))), (0o700, 0o600));
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_second_launch_reaches_the_running_copy() {
    let dir = crate::scratch("wake");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let listener = listen(&dir).unwrap();
        notify_running(&dir);
        tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
            .await
            .expect("the listener saw the second launch")
            .unwrap();
    });
    // A stale socket file from a crash does not stop the next holder.
    rt.block_on(async { listen(&dir).unwrap() });
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_socket_under_tmp_gets_a_private_folder_of_its_own_before_it_is_bound() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::scratch("tmp-socket");
    let folder = std::path::Path::new("/tmp").join(format!("overdesk-test-{}", std::process::id()));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        listen_at(&dir, folder.join("overdesk.sock")).unwrap();
    });
    assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
    // Another user's (here: an open) folder under that name is refused, not bound in.
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    rt.block_on(async {
        assert!(listen_at(&dir, folder.join("overdesk.sock")).is_err());
    });
    let _ = std::fs::remove_dir_all(&folder);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_https_addresses_are_opened() {
    for target in [
        "file:///etc/passwd",
        "calc.exe",
        "http://overdesk.org",
        "/bin/sh",
        "-a Calculator",
        "",
    ] {
        let e = open(target).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{target}");
    }
}

#[test]
fn explorer_gets_the_path_quoted_on_its_own_with_backslashes() {
    let arg = |p: &str| select_arg(std::path::Path::new(p));
    assert_eq!(
        arg(r"C:\Users\Ada B\Downloads\d.txt"),
        r#"/select,"C:\Users\Ada B\Downloads\d.txt""#
    );
    assert_eq!(arg(r"D:\A, B\x,y.txt"), r#"/select,"D:\A, B\x,y.txt""#);
    assert_eq!(arg("C:/Users/Ada/d.txt"), r#"/select,"C:\Users\Ada\d.txt""#);
}
#[test]
fn a_folder_that_cannot_hold_the_lock_never_stops_the_app_starting() {
    let base = crate::scratch("lock-blocked");
    std::fs::write(base.join("file"), b"x").unwrap();
    let keep = std::sync::OnceLock::new();
    assert!(lock_in(&base.join("file").join("store"), &keep));
    assert!(keep.get().is_none(), "there was nothing to hold");
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn a_refused_second_copy_wakes_the_first_and_the_first_is_not_woken_by_itself() {
    let dir = crate::scratch("single");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let keep = std::sync::OnceLock::new();
    assert!(single_instance_in(&dir, &keep), "the first copy takes the lock");
    let listener = rt.block_on(async { listen(&dir).unwrap() });
    let again = {
        let dir = dir.clone();
        std::thread::spawn(move || single_instance_in(&dir, &std::sync::OnceLock::new()))
    };
    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
            .await
            .expect("the running copy was told")
            .unwrap();
    });
    assert!(!again.join().unwrap(), "the second copy is refused");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn each_second_launch_comes_forward_once_and_the_listener_ends_with_its_reader() {
    use iced::futures::StreamExt;
    let dir = crate::scratch("serve");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (tx, mut rx) = iced::futures::channel::mpsc::channel(4);
        let task = tokio::spawn({
            let dir = dir.clone();
            async move { serve(&dir, tx).await }
        });
        while !endpoint(&dir).exists() {
            tokio::task::yield_now().await;
        }
        let wait = std::time::Duration::from_secs(5);
        for _ in 0..2 {
            notify_running(&dir);
            assert_eq!(tokio::time::timeout(wait, rx.next()).await.unwrap(), Some(()));
        }
        drop(rx);
        notify_running(&dir); // the next launch finds nobody reading
        tokio::time::timeout(wait, task)
            .await
            .expect("the listener ended")
            .unwrap();
    });
    // No folder to listen in: it ends at once instead of waiting for a launch that cannot come.
    let (tx, _rx) = iced::futures::channel::mpsc::channel(4);
    let missing = dir.join("no").join("such");
    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), serve(&missing, tx))
            .await
            .unwrap()
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_opener_that_started_is_reaped_and_one_that_did_not_is_an_error() {
    use std::process::Command;
    #[cfg(windows)]
    let ok = {
        let mut c = Command::new("cmd");
        c.args(["/c", "exit"]);
        c
    };
    #[cfg(not(windows))]
    let ok = Command::new("true");
    spawn_reaped(ok).unwrap();
    let e = spawn_reaped(Command::new("overdesk-no-such-program")).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn an_https_address_is_opened_by_the_systems_opener_as_one_argument() {
    let url = "https://overdesk.org/support?a=1&b=2 3";
    let cmd = opener(url).unwrap();
    #[cfg(target_os = "macos")]
    let (program, extra) = ("open", 0);
    #[cfg(windows)]
    let (program, extra) = ("rundll32", 1);
    #[cfg(not(any(target_os = "macos", windows)))]
    let (program, extra) = ("xdg-open", 0);
    assert_eq!(cmd.get_program(), program);
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(
        args.last().copied(),
        Some(std::ffi::OsStr::new(url)),
        "never split or run by a shell"
    );
    assert_eq!(args.len(), 1 + extra);
}

#[cfg(target_os = "macos")]
#[test]
fn finder_selects_the_saved_file() {
    let cmd = reveal_command(std::path::Path::new("/Users/a/Downloads/d.txt"));
    assert_eq!(cmd.get_program(), "open");
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-R", "/Users/a/Downloads/d.txt"]);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn the_file_manager_opens_the_folder_of_the_saved_file() {
    let cmd = reveal_command(std::path::Path::new("/home/a/Downloads/d.txt"));
    assert_eq!(cmd.get_program(), "xdg-open");
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["/home/a/Downloads"]);
}

#[test]
fn a_relaunch_starts_the_same_program_and_a_login_copy_stays_in_the_tray() {
    let exe = std::path::Path::new("/opt/overdesk/overdesk");
    let plain = relaunch_command(exe, false, false);
    assert_eq!(plain.get_program(), exe);
    assert_eq!(plain.get_args().count(), 0);
    let hidden = relaunch_command(exe, true, false);
    assert_eq!(hidden.get_args().collect::<Vec<_>>(), [crate::BACKGROUND_ARG]);
    // A path inside a bundle is only special on a Mac.
    let bundled = std::path::Path::new("/Applications/Overdesk.app/Contents/MacOS/overdesk");
    assert_eq!(relaunch_command(bundled, false, false).get_program(), bundled);
}

#[cfg(target_os = "macos")]
#[test]
fn a_bundle_that_launch_services_refuses_fails_the_relaunch() {
    let exe = std::env::temp_dir().join(format!("overdesk-no-such-{}.app/Contents/MacOS/x", std::process::id()));
    let error = run_relaunch(relaunch_command(&exe, false, true)).unwrap_err();
    assert!(error.to_string().starts_with("open: "), "{error}");
}

#[test]
fn inside_an_app_bundle_a_relaunch_goes_through_launch_services() {
    let exe = std::path::Path::new("/Applications/Overdesk.app/Contents/MacOS/overdesk");
    let cmd = relaunch_command(exe, false, true);
    assert_eq!(cmd.get_program(), "open");
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-n", "/Applications/Overdesk.app"]);
    let cmd = relaunch_command(exe, true, true);
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        ["-n", "/Applications/Overdesk.app", "--args", crate::BACKGROUND_ARG]
    );
}

#[test]
fn each_permission_has_its_own_settings_pane() {
    let input = settings_url(Permission::InputMonitoring);
    let access = settings_url(Permission::Accessibility);
    assert!(input.starts_with("x-apple.systempreferences:com.apple.preference.security?"));
    assert!(input.ends_with("Privacy_ListenEvent") && access.ends_with("Privacy_Accessibility"));
}

#[test]
fn the_controller_listens_everywhere_on_the_app_port_and_names_this_computer() {
    let config = controller_config(Some("Ada's Mac".into()), (1440, 900));
    assert_eq!(config.listen, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT));
    assert!(config.discovery && config.admit.is_none());
    assert_eq!(config.store_dir, store_dir());
    let me = config.me;
    assert_eq!(
        (me.name.as_str(), me.width, me.height, me.features),
        ("Ada's Mac", 1440, 900, 0)
    );
    assert_eq!(me.os, overdeskd::this_os());
    assert_eq!(
        controller_config(None, (0, 0)).me.name,
        FALLBACK_NAME,
        "an unreadable name"
    );
}

#[test]
fn the_displays_are_listed_by_size() {
    let rect = |w, h| overdesk_proto::Rect { x: 0, y: 0, w, h };
    assert_eq!(displays_text(&[]), "");
    assert_eq!(
        displays_text(&[rect(1440, 900), rect(1920, 1080)]),
        "1440x900, 1920x1080"
    );
}

#[test]
fn the_computer_has_a_clean_name_and_an_address_on_the_network_or_none() {
    let name = device_name();
    assert!(!name.trim().is_empty() && name.chars().count() <= 64);
    assert!(!name.chars().any(char::is_control), "{name:?}");
    assert_eq!(name, clean_name(&name), "already clean");
    assert!(lan_ip().is_none_or(|ip| !ip.is_unspecified() && !ip.is_multicast()));
}

#[test]
fn only_a_real_ipv4_address_is_this_computers_address_on_the_network() {
    let at = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
    assert_eq!(routable(at("192.168.1.9:5000")), Some(Ipv4Addr::new(192, 168, 1, 9)));
    assert_eq!(routable(at("0.0.0.0:5000")), None, "no route chose an interface");
    assert_eq!(routable(at("[fe80::1]:5000")), None, "IPv6 is not offered");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn other_systems_need_no_permissions() {
    assert_eq!(permissions(), (true, true));
}

#[cfg(target_os = "macos")]
#[test]
fn a_program_that_prints_gives_its_output_trimmed_and_anything_else_gives_none() {
    assert_eq!(command_output("echo", &["  hi  "]).as_deref(), Some("hi"));
    assert_eq!(command_output("true", &[]), None, "nothing printed");
    assert_eq!(command_output("sh", &["-c", "echo x; exit 1"]), None, "it failed");
    assert_eq!(command_output("overdesk-no-such-program", &[]), None);
}
#[cfg(unix)]
#[test]
fn a_long_store_path_uses_the_runtime_folder_when_it_fits_else_a_private_folder_in_tmp() {
    use std::os::unix::fs::MetadataExt;
    let base = crate::scratch("endpoint");
    let long = base.join("d".repeat(120));
    std::fs::create_dir_all(&long).unwrap();
    let uid = std::fs::metadata(&long).unwrap().uid();
    let run = std::path::PathBuf::from("/run/user/501");
    assert_eq!(endpoint_with(&long, Some(run.clone())), run.join("overdesk.sock"));
    let too_long = std::path::PathBuf::from(format!("/run/{}", "r".repeat(100)));
    let tmp = std::path::Path::new("/tmp")
        .join(format!("overdesk-{uid}"))
        .join("overdesk.sock");
    assert_eq!(
        endpoint_with(&long, Some(too_long)),
        tmp,
        "a runtime folder that is itself too long"
    );
    assert_eq!(endpoint_with(&long, None), tmp);
    assert_eq!(
        endpoint_with(&base, None),
        base.join("overdesk.sock"),
        "a short store keeps its own"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn a_private_folder_that_cannot_be_made_is_an_error() {
    let base = crate::scratch("priv-missing");
    let e = private_folder(&base.join("no").join("such"), 0).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn waking_a_copy_that_is_not_there_does_nothing_and_makes_no_endpoint() {
    let dir = crate::scratch("wake-none");
    notify_running(&dir);
    assert!(!endpoint(&dir).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_relaunch_starts_this_program_except_from_a_linux_appimage() {
    let this = std::env::current_exe().unwrap();
    assert_eq!(relaunch_exe(None).unwrap(), this);
    let image = std::path::PathBuf::from("/home/a/Overdesk.AppImage");
    let chosen = relaunch_exe(Some(image.clone())).unwrap();
    assert_eq!(chosen, if cfg!(target_os = "linux") { image } else { this });
}

#[test]
fn a_hung_up_hand_off_is_not_a_failure_but_a_refusal_is() {
    use std::io::{Error, ErrorKind};
    assert!(hand_off_done(&Error::from(ErrorKind::BrokenPipe)));
    assert!(hand_off_done(&Error::from(ErrorKind::ConnectionReset)));
    assert!(!hand_off_done(&Error::from(ErrorKind::ConnectionRefused)));
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn the_quit_runs_before_the_post_that_ends_the_app_returns() {
    use objc2_foundation::{NSNotificationCenter, NSString};
    let center = NSNotificationCenter::new(); // its own: nothing in this process is told to end
    let (tx, rx) = std::sync::mpsc::channel();
    os::on_system_quit(&center, move || tx.send(()).unwrap());
    let post = |name: &NSString| {
        // SAFETY: no object is given, so nothing can have the wrong type.
        unsafe { center.postNotificationName_object(name, None) };
        rx.try_iter().count()
    };
    assert_eq!(post(&NSString::from_str("another")), 0);
    // SAFETY: a constant of AppKit, which is linked.
    let terminate = unsafe { objc2_app_kit::NSApplicationWillTerminateNotification };
    assert_eq!(post(terminate), 1);
}

#[test]
fn the_browser_and_the_file_manager_are_each_systems_own() {
    let (open, reveal) = if cfg!(target_os = "macos") {
        ("open", "open")
    } else if cfg!(windows) {
        ("rundll32", "explorer")
    } else {
        ("xdg-open", "xdg-open")
    };
    let command = opener("https://overdesk.org/a?b=1&c=2").unwrap();
    assert_eq!(command.get_program(), open);
    assert_eq!(command.get_args().last().unwrap(), "https://overdesk.org/a?b=1&c=2");
    assert_eq!(reveal_command(std::path::Path::new("/tmp/d.txt")).get_program(), reveal);
}

#[cfg(windows)]
#[test]
fn each_second_launch_comes_forward_once_through_the_pipe_and_the_listener_ends_with_its_reader() {
    use iced::futures::StreamExt;
    let dir = crate::scratch("serve-pipe");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert!(endpoint(&dir).starts_with(r"\\.\pipe\overdesk-"));
    rt.block_on(async {
        let (tx, mut rx) = iced::futures::channel::mpsc::channel(4);
        let task = tokio::spawn({
            let dir = dir.clone();
            async move { serve(&dir, tx).await }
        });
        let wait = std::time::Duration::from_millis(300);
        // The pipe is made a moment after the task starts: knock until it answers.
        for _ in 0..2 {
            loop {
                notify_running(&dir);
                if tokio::time::timeout(wait, rx.next()).await == Ok(Some(())) {
                    break;
                }
            }
        }
        drop(rx);
        for _ in 0..50 {
            notify_running(&dir); // the next launch finds nobody reading
            if task.is_finished() {
                break;
            }
            tokio::time::sleep(wait).await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("the listener ended")
            .unwrap();
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn a_request_to_end_arrives_as_one_item() {
    use iced::futures::StreamExt;
    // Registered first, so the signal never takes its default action in the test process, whatever the stream's timing.
    let _guard = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    let mut stream = Box::pin(end_requests());
    let pid = std::process::id().to_string();
    let asked = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            std::process::Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap();
            if let Ok(item) = tokio::time::timeout(std::time::Duration::from_millis(100), stream.next()).await {
                return item;
            }
        }
    })
    .await;
    assert_eq!(asked.unwrap(), Some(()));
}

/// The child of [`a_later_request_to_end_ends_the_process_at_once`]: it does nothing unless that test started it.
#[cfg(unix)]
#[test]
fn second_request_child() {
    use iced::futures::StreamExt;
    if std::env::var_os("OVERDESK_TEST_SIGNAL_CHILD").is_none() {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            // Registered first, so the signal never takes its default action here.
            let _guard = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            let mut stream = Box::pin(end_requests());
            let mut ready = false;
            loop {
                tokio::select! {
                    item = stream.next() => {
                        assert_eq!(item, Some(()));
                        println!("asked");
                        stream.next().await;
                        unreachable!("the second request ends the process");
                    }
                    () = tokio::time::sleep(std::time::Duration::from_millis(50)), if !ready => {
                        ready = true;
                        println!("ready");
                    }
                }
            }
        });
}

#[cfg(unix)]
#[test]
fn a_later_request_to_end_ends_the_process_at_once() {
    use std::io::BufRead;
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sys::tests::second_request_child", "--nocapture"])
        .env("OVERDESK_TEST_SIGNAL_CHILD", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let term = || {
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap();
    };
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut seen = |want: &str| {
        for line in lines.by_ref() {
            if line.unwrap() == want {
                return;
            }
        }
        panic!("the child ended before saying {want}");
    };
    seen("ready");
    // The child lives on for the first request, and for a second one that comes with it ...
    term();
    seen("asked");
    term();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        child.try_wait().unwrap().is_none(),
        "a request together with the first ended it"
    );
    // ... and ends on one that comes after the patience (the child has drained the pair by then).
    std::thread::sleep(super::QUIT_PATIENCE + std::time::Duration::from_millis(800));
    term();
    let status = child.wait().unwrap();
    assert!(status.success(), "ended at once with status 0: {status:?}");
}
