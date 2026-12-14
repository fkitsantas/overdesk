#[cfg(unix)]
use super::StoreWarning;
#[cfg(any(free_unix, target_os = "macos"))]
use super::Zeroizing;
#[cfg(free_unix)]
use super::finish_import;
use super::{Plan, plan, ss_cleared, within};

/// The backend choice for every combination of Secret Service state and file key.
#[test]
fn plan_covers_all_states() {
    let (a, b): (&[u8], &[u8]) = (b"a", b"b");
    assert_eq!(plan(Some(Some(a)), Some(a), true), Plan::UseSecretService);
    assert_eq!(plan(Some(Some(a)), None, true), Plan::UseSecretService);
    assert_eq!(plan(Some(None), Some(a), true), Plan::Migrate);
    assert_eq!(plan(Some(None), None, true), Plan::UseFile);
    assert_eq!(plan(None, Some(a), true), Plan::UseFile);
    assert_eq!(plan(None, None, true), Plan::UseFile);
    // A reset while the keyring was locked wrote key.der: it beats the stale Secret Service key.
    assert_eq!(plan(Some(Some(a)), Some(b), true), Plan::Migrate);
    // ... but a file that is not this device's key, or that others could have written, never does.
    assert_eq!(plan(Some(Some(a)), Some(b), false), Plan::UseSecretService);
    assert_eq!(
        plan(Some(None), Some(b), false),
        Plan::UseFile,
        "a file others could have written is not copied into the keyring either"
    );
}

/// A delete fails only when a Secret Service copy may remain, never for a machine with no service.
#[test]
fn a_delete_with_no_secret_service_is_clean_but_a_locked_one_is_not() {
    assert!(ss_cleared(None), "no service, no default collection: nothing to remove");
    assert!(ss_cleared(Some(Some(()))), "every item removed");
    assert!(!ss_cleared(Some(None)), "locked, or an item would not go");
}

/// A key store call that never answers is given up, and one that panics is not waited for.
#[test]
fn a_call_that_hangs_or_panics_gives_nothing_and_one_that_answers_gives_its_answer() {
    use std::time::Duration;
    let long = Duration::from_secs(60);
    assert_eq!(within(long, || 7), Some(7));
    let start = std::time::Instant::now();
    assert_eq!(within(long, || -> u8 { panic!("a test panic") }), None);
    let (_held, never) = std::sync::mpsc::channel::<u8>();
    assert_eq!(within(Duration::from_millis(50), move || never.recv()), None);
    assert!(start.elapsed() < long, "neither waits for the long limit");
}

/// A scratch store folder holding a fresh `cert.der` and the `key.der` of the same identity.
#[cfg(unix)]
fn store_with_key() -> (tempfile::TempDir, Zeroizing<Vec<u8>>) {
    use std::os::unix::fs::PermissionsExt;
    let (cert, key) = crate::transport::Identity::generate().unwrap().to_der();
    let scratch = tempfile::tempdir().unwrap();
    std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(scratch.path().join("cert.der"), cert).unwrap();
    std::fs::write(scratch.path().join("key.der"), &*key).unwrap();
    std::fs::set_permissions(scratch.path().join("key.der"), std::fs::Permissions::from_mode(0o600)).unwrap();
    (scratch, key)
}

/// Only this device's own key, in a plain private file of a private folder, may replace the keyring's.
#[cfg(unix)]
#[test]
fn a_key_file_replaces_the_keyring_key_only_when_it_is_ours_and_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    let (scratch, key) = store_with_key();
    let (dir, file) = (scratch.path(), scratch.path().join("key.der"));
    assert!(super::file_may_replace(dir, &key), "the legitimate case");
    // Garbage, empty, and another device's key do not match cert.der.
    let other = crate::transport::Identity::generate().unwrap().to_der().1;
    for bad in [&b"garbage"[..], &[][..], &other[..]] {
        assert!(!super::file_may_replace(dir, bad));
    }
    mode(&file, 0o660);
    assert!(!super::file_may_replace(dir, &key), "a group-writable file");
    mode(&file, 0o600);
    mode(dir, 0o770);
    assert!(!super::file_may_replace(dir, &key), "a group-writable folder");
    mode(dir, 0o700);
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(dir.join("cert.der"), &file).unwrap();
    assert!(!super::file_may_replace(dir, &key), "a link is not a plain file");
}

/// A `key.der` that cannot be deleted says so, so `save` can empty it instead.
#[cfg(unix)]
#[test]
fn a_key_file_that_cannot_be_removed_is_reported() {
    let (scratch, _) = store_with_key();
    let mut w = Vec::new();
    super::remove_stale_key_file(scratch.path(), &mut w);
    assert!(!scratch.path().join("key.der").exists() && w.is_empty());
    super::remove_stale_key_file(scratch.path(), &mut w);
    assert!(w.is_empty(), "already gone is fine");
    std::fs::create_dir(scratch.path().join("key.der")).unwrap(); // remove_file fails on a folder
    super::remove_stale_key_file(scratch.path(), &mut w);
    assert!(matches!(w[..], [StoreWarning::StaleKeyFile(_)]));
}

/// A `key.der` beside the keyring key goes if it is the same, and is only warned about if it differs.
#[cfg(unix)]
#[test]
fn a_stray_key_file_is_kept_and_warned_about_and_a_copy_is_removed() {
    let (scratch, key) = store_with_key();
    let (dir, mut w) = (scratch.path(), Vec::new());
    super::settle_key_file(dir, Some(b"other"), Some(&key), &mut w);
    assert!(matches!(w[..], [StoreWarning::StrayKeyFile]));
    assert!(dir.join("key.der").exists(), "a stray file is left alone");
    super::settle_key_file(dir, None, Some(&key), &mut w);
    assert!(dir.join("key.der").exists() && w.len() == 1, "no file, nothing to do");
    super::settle_key_file(dir, Some(&key), Some(&key), &mut w);
    assert!(
        !dir.join("key.der").exists() && w.len() == 1,
        "a copy of the keyring key goes"
    );
}

/// A `key.der` that cannot be deleted is emptied, so it is never read back as a key.
#[cfg(unix)]
#[test]
fn a_key_file_that_cannot_be_removed_is_emptied() {
    use std::os::unix::fs::PermissionsExt;
    if super::super::effective_uid() == 0 {
        return; // root can delete in a read-only folder, so there is nothing to see
    }
    let (scratch, _) = store_with_key();
    let mode = |m| std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500); // a read-only folder: the file cannot go, but it can be written
    let mut w = Vec::new();
    super::remove_stale_key_file(scratch.path(), &mut w);
    mode(0o700);
    assert!(matches!(w[..], [StoreWarning::StaleKeyFile(_)]));
    assert_eq!(std::fs::read(scratch.path().join("key.der")).unwrap(), b"");
}

/// Only a plain file is emptied: a link is not followed to its target and nothing is created.
#[cfg(unix)]
#[test]
fn emptying_a_key_file_never_follows_a_link_or_creates_one() {
    let scratch = tempfile::tempdir().unwrap();
    let (target, link) = (scratch.path().join("target"), scratch.path().join("key.der"));
    std::fs::write(&target, b"precious").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(!super::empty_plain_file(&link));
    assert_eq!(std::fs::read(&target).unwrap(), b"precious");
    std::fs::remove_file(&link).unwrap();
    assert!(!super::empty_plain_file(&link));
    assert!(!link.exists(), "a missing file is not created");
    std::fs::write(&link, b"key").unwrap();
    assert!(super::empty_plain_file(&link), "a plain file is emptied");
    assert_eq!(std::fs::read(&link).unwrap(), b"");
}

/// This process's pid, as the peer [`imp::serve_on`] expects.
#[cfg(target_os = "macos")]
fn me() -> i32 {
    std::process::id().cast_signed()
}

/// Asks [`imp::serve_on`] one request from a peer in this very process (so, our own code), echoing
/// its challenge, and returns the reply.
#[cfg(target_os = "macos")]
fn ask(frame: &[u8]) -> (u8, Vec<u8>) {
    use std::io::{Read, Write};
    let (mut mine, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let served = std::thread::spawn(move || super::imp::serve_on(theirs, me(), super::imp::challenge));
    let mut nonce = [0u8; super::helper::NONCE];
    mine.read_exact(&mut nonce).unwrap();
    mine.write_all(&nonce).unwrap();
    mine.write_all(frame).unwrap();
    let mut reply = Vec::new();
    mine.read_to_end(&mut reply).unwrap();
    assert!(served.join().unwrap(), "it answered");
    let (status, payload) = super::helper::decode_reply(&reply).unwrap();
    (status, payload.to_vec())
}

#[cfg(target_os = "macos")]
#[test]
fn our_own_code_is_answered_only_when_it_is_the_expected_process() {
    use super::helper::{FAILED, Op, encode_request};
    use std::io::{Read, Write};
    // Another service is refused by the frame decoder, so the Keychain is never reached.
    let frame = encode_request(Op::Load, "not-ours", "/x", &[]);
    assert_eq!(ask(&frame).0, FAILED, "the expected process gets an answer");
    // The same request without the challenge echoed (written before the challenge existed): no answer.
    let (mut mine, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    mine.write_all(&[0; super::helper::NONCE]).unwrap();
    mine.write_all(&frame).unwrap();
    let served = std::thread::spawn(move || super::imp::serve_on(theirs, me(), super::imp::challenge));
    let mut reply = Vec::new();
    mine.read_to_end(&mut reply).unwrap();
    assert!(!served.join().unwrap(), "a stale request is refused");
    assert_eq!(
        reply.len(),
        super::helper::NONCE,
        "only the challenge was sent: {reply:?}"
    );
    let (mut mine, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    mine.write_all(&frame).unwrap();
    let served = std::thread::spawn(move || super::imp::serve_on(theirs, me() + 1, super::imp::challenge));
    let mut reply = Vec::new();
    mine.read_to_end(&mut reply).unwrap();
    assert!(
        !served.join().unwrap() && reply.is_empty(),
        "same code, other process: no answer"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs OVERDESK_REAL_KEYCHAIN=1"]
fn the_helper_serves_its_own_code_one_item_at_a_time_and_refuses_any_other_item() {
    use super::helper::{FAILED, NOT_FOUND, OK, Op, encode_request as req};
    assert!(
        real_keychain(),
        "this test uses the real Keychain: set OVERDESK_REAL_KEYCHAIN=1"
    );
    let account = format!("/overdesk-serve-test-{}", std::process::id());
    let (load, delete) = (
        req(Op::Load, super::SERVICE, &account, &[]),
        req(Op::Delete, super::SERVICE, &account, &[]),
    );
    let outcome = std::panic::catch_unwind(|| {
        assert_eq!(ask(&load), (NOT_FOUND, vec![]));
        assert_eq!(ask(&req(Op::Save, super::SERVICE, &account, b"one")), (OK, vec![]));
        assert_eq!(ask(&req(Op::Save, super::SERVICE, &account, b"two")), (OK, vec![]));
        assert_eq!(ask(&load), (OK, b"two".to_vec()));
        assert_eq!(ask(&delete), (OK, vec![]));
        assert_eq!(ask(&load), (NOT_FOUND, vec![]));
        assert_eq!(ask(&delete), (NOT_FOUND, vec![]), "nothing there, nothing to delete");
        // Items of any other service or of no absolute path are never touched.
        for (bad, why) in [
            (req(Op::Load, "com.apple.other", &account, &[]), "service refused"),
            (req(Op::Load, super::SERVICE, "relative", &[]), "account refused"),
            (vec![9].into(), "unknown operation"),
        ] {
            assert_eq!(ask(&bad), (FAILED, why.as_bytes().to_vec()));
        }
    });
    ask(&delete);
    outcome.unwrap();
}

#[test]
fn helper_frames_round_trip_and_refuse_other_services() {
    use super::helper::{Op, decode_reply, decode_request, encode_reply, encode_request};
    let frame = encode_request(Op::Save, super::SERVICE, "/a/b", b"secret");
    let req = decode_request(&frame[..]).unwrap();
    assert_eq!(
        (req.op, req.service.as_str(), req.account.as_str()),
        (Op::Save, super::SERVICE, "/a/b")
    );
    assert_eq!(req.secret.as_slice(), b"secret");
    let named = encode_request(Op::Load, super::SECRETS, "/a/b#n", &[]);
    assert!(decode_request(&named[..]).is_ok());
    let delete = encode_request(Op::Delete, super::SERVICE, "/a/b", &[]);
    assert_eq!(decode_request(&delete[..]).unwrap().op, Op::Delete);
    for bad in [
        encode_request(Op::Load, "com.apple.other", "/a/b", &[]),
        encode_request(Op::Load, super::SERVICE, "relative", &[]),
        encode_request(Op::Load, super::SERVICE, "", &[]),
    ] {
        assert!(decode_request(&bad[..]).is_err());
    }
    assert!(decode_request(&frame[..frame.len() - 1]).is_err(), "truncated");
    assert!(decode_request(&[9u8][..]).is_err(), "unknown op");
    let mut big = frame.to_vec();
    let n = big.len();
    big[n - 10..n - 6].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(decode_request(&big[..]).is_err(), "oversized secret");
    let reply = encode_reply(super::helper::OK, b"key");
    let (status, payload) = decode_reply(&reply).unwrap();
    assert_eq!((status, payload.as_slice()), (super::helper::OK, &b"key"[..]));
    assert_ne!(super::helper::NOT_FOUND, super::helper::FAILED);
    assert!(decode_reply(&reply[..2]).is_err());
    assert!(decode_reply(&[&reply[..], &[0]].concat()).is_err());
}

/// The legacy file goes only when the OS store gave back the identical key; every other
/// outcome keeps it and says why.
#[cfg(free_unix)]
#[test]
fn an_import_deletes_key_der_only_after_an_identical_read_back() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().to_path_buf();
    let file = dir.join("key.der");
    std::fs::write(&file, b"key").unwrap();
    let mut w = Vec::new();
    finish_import(&dir, b"key", Ok(None), &mut w);
    finish_import(&dir, b"key", Ok(Some(Zeroizing::new(b"other".to_vec()))), &mut w);
    finish_import(&dir, b"key", Err("no".into()), &mut w);
    assert!(file.exists());
    assert_eq!(
        w,
        [
            StoreWarning::ImportNotReadBack,
            StoreWarning::ImportNotReadBack,
            StoreWarning::ImportFailed("no".into())
        ]
    );
    finish_import(&dir, b"key", Ok(Some(Zeroizing::new(b"key".to_vec()))), &mut w);
    assert!(!file.exists());
    assert_eq!(w.len(), 3);
    // A key.der that will not go (a folder in its place) stays, and says why.
    std::fs::create_dir(&file).unwrap();
    finish_import(&dir, b"key", Ok(Some(Zeroizing::new(b"key".to_vec()))), &mut w);
    assert!(
        file.exists() && matches!(w[3..], [StoreWarning::MigratedKeyFileKept(_)]),
        "{w:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_that_is_missing_or_silent_never_yields_a_secret() {
    use super::helper::{Op, Request};
    use super::imp::{ChildError, via_child};
    let req = Request {
        op: Op::Load,
        service: super::SERVICE.into(),
        account: "/overdesk-no-such-account".into(),
        secret: Zeroizing::new(Vec::new()),
    };
    let run = |exe: &str| via_child(std::path::Path::new(exe), &req, super::imp::TIMEOUT);
    // Gone, or exiting at once without a word (as a replaced executable does): the caller may fall back.
    assert!(matches!(run("/nonexistent/overdesk"), Err(ChildError::Unavailable(_))));
    assert!(matches!(run("/usr/bin/false"), Err(ChildError::Unavailable(_))));
    // The same with a request too big for the socket's buffers, so the write meets the closed end.
    let big = Request {
        op: Op::Save,
        service: req.service.clone(),
        account: req.account.clone(),
        secret: Zeroizing::new(vec![7; super::helper::MAX]),
    };
    let gone = via_child(std::path::Path::new("/usr/bin/false"), &big, super::imp::TIMEOUT);
    assert!(matches!(gone, Err(ChildError::Unavailable(_))));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs OVERDESK_REAL_KEYCHAIN=1"]
fn a_helper_that_cannot_start_falls_back_to_the_keychain_in_this_process() {
    use super::helper::{NOT_FOUND, Op, Request};
    assert!(
        real_keychain(),
        "this test uses the real Keychain: set OVERDESK_REAL_KEYCHAIN=1"
    );
    let account = format!("/overdesk-fallback-test-{}", std::process::id());
    let req = |op| Request {
        op,
        service: super::SERVICE.into(),
        account: account.clone(),
        secret: Zeroizing::new(b"fallback".to_vec()),
    };
    let gone = Some(std::path::Path::new("/usr/bin/false"));
    let outcome = std::panic::catch_unwind(|| {
        assert_eq!(super::imp::answer(gone, &req(Op::Load)).unwrap().0, NOT_FOUND);
        super::imp::answer(gone, &req(Op::Save)).unwrap();
        let (_, secret) = super::imp::answer(None, &req(Op::Load)).unwrap();
        assert_eq!(
            secret.as_slice(),
            b"fallback",
            "what the fallback saved is what any path reads"
        );
    });
    super::imp::answer(None, &req(Op::Delete)).unwrap();
    outcome.unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn a_failed_reply_is_an_error_with_its_text_and_a_missing_item_is_not() {
    use super::helper::{FAILED, NOT_FOUND, OK};
    use super::imp::unit;
    assert!(unit((OK, Zeroizing::new(Vec::new()))).is_ok());
    assert!(unit((NOT_FOUND, Zeroizing::new(Vec::new()))).is_ok());
    assert!(matches!(unit((FAILED, Zeroizing::new(b"boom".to_vec()))), Err(super::NetError::Io(m)) if m == "boom"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_keychain_error_is_a_failed_reply_with_its_text_and_a_missing_item_is_not() {
    use super::helper::{FAILED, NOT_FOUND, OK};
    use super::imp::status;
    use security_framework::base::Error;
    assert_eq!(
        status(Ok(Zeroizing::new(b"s".to_vec()))),
        (OK, Zeroizing::new(b"s".to_vec()))
    );
    assert_eq!(
        status(Err(Error::from_code(-25300))),
        (NOT_FOUND, Zeroizing::new(vec![]))
    );
    let (code, text) = status(Err(Error::from_code(-25293)));
    assert_eq!(code, FAILED);
    assert!(
        text.starts_with(b"io: keychain: "),
        "{}",
        String::from_utf8_lossy(&text)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_loaded_reply_is_the_secret_nothing_or_an_error() {
    use super::helper::{FAILED, NOT_FOUND, OK};
    use super::imp::secret;
    let reply = |s, p: &[u8]| (s, Zeroizing::new(p.to_vec()));
    assert_eq!(secret(reply(OK, b"k")).unwrap().unwrap().as_slice(), b"k");
    assert!(secret(reply(NOT_FOUND, b"")).unwrap().is_none());
    assert!(matches!(secret(reply(FAILED, b"boom")), Err(super::NetError::Io(m)) if m == "boom"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_peer_that_is_no_socket_is_refused_before_anything_is_read() {
    use std::os::fd::OwnedFd;
    let file = std::fs::File::open("/dev/null").unwrap();
    assert!(!super::imp::serve_on(
        std::os::unix::net::UnixStream::from(OwnedFd::from(file)),
        me(),
        super::imp::challenge
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn a_peer_that_leaves_before_its_request_is_complete_gets_no_answer() {
    // Gone before or after the server starts reading: either way it gets no answer.
    let (mine, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let served = std::thread::spawn(move || super::imp::serve_on(theirs, me(), super::imp::challenge));
    drop(mine);
    assert!(!served.join().unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_that_answers_nonsense_or_never_is_a_failure_and_not_a_fallback() {
    use super::helper::{Op, Request};
    use super::imp::{ChildError, TIMEOUT, answer, via_child};
    use std::{path::Path, time::Duration};
    let req = Request {
        op: Op::Load,
        service: super::SERVICE.into(),
        account: "/overdesk-no-such-account".into(),
        secret: Zeroizing::new(Vec::new()),
    };
    // echo exits cleanly after writing a line that is no reply.
    let nonsense = via_child(Path::new("/bin/echo"), &req, TIMEOUT);
    assert!(matches!(nonsense, Err(ChildError::Failed(m)) if m.starts_with("keychain helper:")));
    assert!(matches!(
        answer(Some(Path::new("/bin/echo")), &req),
        Err(super::NetError::Io(_))
    ));
    // cat echoes the request and then waits for more, so it never closes its end.
    let silent = via_child(Path::new("/bin/cat"), &req, Duration::from_millis(300));
    assert!(matches!(silent, Err(ChildError::Failed(m)) if m.contains("timed out")));
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_that_is_not_our_code_never_gets_the_request() {
    use super::helper::{Op, Request};
    use super::imp::{ChildError, TIMEOUT, via_child};
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let (exe, got) = (scratch.path().join("swapped"), scratch.path().join("got"));
    // Echoes a challenge as the helper would, then keeps whatever it is sent. The file exists before the
    // challenge is written, so it is there even when the parent stops the script straight after reading it.
    let script = format!(
        "#!/bin/sh\n: > '{0}'\nprintf 0123456789abcdef\ncat >> '{0}'\n",
        got.display()
    );
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let req = Request {
        op: Op::Save,
        service: super::SERVICE.into(),
        account: "/overdesk-no-such-account".into(),
        secret: Zeroizing::new(b"plaintext secret".to_vec()),
    };
    let r = via_child(&exe, &req, TIMEOUT);
    assert!(
        matches!(r, Err(ChildError::Unavailable(_))),
        "falls back to the Keychain in-process"
    );
    assert!(got.exists(), "the script ran and received the request");
    let sent = std::fs::read(&got).unwrap();
    assert!(!sent.windows(6).any(|w| w == b"secret"), "the secret was sent");
}

#[cfg(unix)]
#[test]
fn a_named_secret_file_others_can_write_is_not_believed() {
    use std::os::unix::fs::PermissionsExt;
    let (scratch, _) = store_with_key();
    let file = scratch.path().join("secret-seed.bin");
    std::fs::write(&file, b"x").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(super::secret_file_is_ours(scratch.path(), "seed"));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o660)).unwrap();
    assert!(
        !super::secret_file_is_ours(scratch.path(), "seed"),
        "group-writable file"
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(
        !super::secret_file_is_ours(scratch.path(), "seed"),
        "group-writable folder"
    );
}

/// The real DPAPI backend (the other tests run on the in-memory stand-in): a secret comes back,
/// a damaged blob is an error and never "no key", and a missing one is not an error.
#[cfg(windows)]
#[test]
fn the_dpapi_backend_round_trips_and_refuses_a_damaged_blob() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = Vec::new();
    for name in [None, Some("seed")] {
        assert!(super::imp::load(dir.path(), name, &mut w).unwrap().is_none());
        super::imp::delete(dir.path(), name).unwrap();
        super::imp::save(dir.path(), name, b"secret bytes", &mut w).unwrap();
        let got = super::imp::load(dir.path(), name, &mut w).unwrap();
        assert_eq!(got.as_deref().map(Vec::as_slice), Some(&b"secret bytes"[..]));
        let file = dir
            .path()
            .join(name.map_or_else(|| "key.dpapi".to_owned(), |n| format!("secret-{n}.dpapi")));
        assert_ne!(std::fs::read(&file).unwrap(), b"secret bytes", "stored in the clear");
        std::fs::write(&file, b"not a dpapi blob").unwrap();
        assert!(super::imp::load(dir.path(), name, &mut w).is_err());
        super::imp::delete(dir.path(), name).unwrap();
        assert!(super::imp::load(dir.path(), name, &mut w).unwrap().is_none());
    }
}

/// A plain file that cannot be opened for writing is not emptied, and keeps what it holds.
#[cfg(unix)]
#[test]
fn a_read_only_key_file_is_not_emptied() {
    use std::os::unix::fs::PermissionsExt;
    if super::super::effective_uid() == 0 {
        return; // root writes anything, so there is nothing to see
    }
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("key.der");
    std::fs::write(&file, b"key").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(!super::empty_plain_file(&file));
    assert_eq!(std::fs::read(&file).unwrap(), b"key");
}

#[cfg(target_os = "macos")]
#[test]
fn the_device_key_and_a_named_secret_are_separate_keychain_items_named_by_the_folder() {
    let dir = std::path::Path::new("/a/store");
    assert_eq!(super::imp::target(dir, None), (super::SERVICE, "/a/store".to_owned()));
    assert_eq!(
        super::imp::target(dir, Some("seed")),
        (super::SECRETS, "/a/store#seed".to_owned())
    );
}

/// Environment variable telling a helper child of [`helper_child`] what to do.
#[cfg(target_os = "macos")]
const CHILD_MODE: &str = "OVERDESK_TEST_HELPER_MODE";

/// A script in `dir` that execs this test binary as a helper child doing `mode` (see
/// [`helper_child_entry`]). The exec keeps the script's pid, so the child the parent checks is this
/// very code. The harness's own output goes to `/dev/null`; the socket stays on stdin.
#[cfg(target_os = "macos")]
fn helper_child(dir: &std::path::Path, mode: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let exe = std::env::current_exe().unwrap();
    let script = dir.join(mode);
    let body = format!(
        "#!/bin/sh\n{CHILD_MODE}={mode} exec '{}' --ignored --exact store::keystore::tests::helper_child_entry \
         --test-threads=1 >/dev/null 2>&1\n",
        exe.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    script
}

/// Not a check of its own: the body of the helper children [`helper_child`] starts, which does
/// nothing in any other process. `serve` is the real helper; the others misbehave after sending a
/// challenge and reading its echo: `quit` reads no request, `mute` never replies, `silent` exits without a reply, and
/// `garbage` replies with no frame.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "the entry point of helper children that other tests start"]
fn helper_child_entry() {
    use std::io::{Read, Write};
    use std::os::fd::AsFd;
    let Some(mode) = std::env::var(CHILD_MODE).ok() else {
        return;
    };
    if mode == "serve" {
        super::keychain_helper_main(); // a helper child exits in there
        unreachable!("the helper environment is set");
    }
    let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let mut sock = std::os::unix::net::UnixStream::from(fd);
    sock.write_all(&[7; super::helper::NONCE]).unwrap();
    // The parent writes only once it has checked this process, so the echo means the check is over.
    let mut echo = [0; super::helper::NONCE];
    sock.read_exact(&mut echo).unwrap();
    if mode == "quit" {
        return;
    }
    let _ = super::helper::decode_request(&mut sock); // read, though its account is refused
    match mode.as_str() {
        "mute" => std::thread::sleep(std::time::Duration::from_secs(60)),
        "garbage" => sock.write_all(b"x").unwrap(),
        _ => {}
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_of_our_own_code_is_answered_or_refused_by_what_it_does_after_the_challenge() {
    use super::helper::{FAILED, Op, Request};
    use super::imp::{ChildError, TIMEOUT, answer, via_child};
    let scratch = tempfile::tempdir().unwrap();
    let child = |mode| helper_child(scratch.path(), mode);
    let req = |secret: usize| Request {
        op: Op::Load,
        service: super::SERVICE.into(),
        account: "not-absolute".into(), // refused before any Keychain call
        secret: Zeroizing::new(vec![7; secret]),
    };
    // The real helper answers (here: refuses the account), in a child and through `answer`.
    assert_eq!(super::probe_with(&child("serve")), Ok("account refused".to_owned()));
    let (status, text) = answer(Some(&child("serve")), &req(0)).unwrap();
    assert_eq!((status, text.as_slice()), (FAILED, &b"account refused"[..]));
    assert!(super::probe_with(std::path::Path::new("/usr/bin/false")).is_err());
    // Gone before taking a request too big for the socket's buffers: the write fails, and the caller may fall back.
    let quit = via_child(&child("quit"), &req(super::helper::MAX), TIMEOUT);
    assert!(matches!(quit, Err(ChildError::Unavailable(m)) if m == "request not delivered"));
    // Took the request and said nothing: a refusal, which may fall back.
    let silent = via_child(&child("silent"), &req(0), TIMEOUT);
    assert!(matches!(silent, Err(ChildError::Unavailable(m)) if m.contains("no reply")));
    // Took it and answered nonsense, or never: a failure, never a fallback.
    let garbage = via_child(&child("garbage"), &req(0), TIMEOUT);
    assert!(matches!(garbage, Err(ChildError::Failed(m)) if m.starts_with("keychain helper:")));
    let mute = via_child(&child("mute"), &req(0), std::time::Duration::from_secs(3));
    assert!(matches!(mute, Err(ChildError::Failed(m)) if m.contains("timed out")));
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_with_no_randomness_for_a_challenge_sends_nothing() {
    use std::io::Read;
    let (mut mine, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(!super::imp::serve_on(theirs, me(), || None));
    let mut sent = Vec::new();
    mine.read_to_end(&mut sent).unwrap();
    assert!(sent.is_empty(), "{sent:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_request_another_process_sends_after_our_echo_gets_no_answer() {
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    let (mut mine, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let served = std::thread::spawn(move || super::imp::serve_on(theirs, me(), super::imp::challenge));
    let mut nonce = [0u8; super::helper::NONCE];
    mine.read_exact(&mut nonce).unwrap();
    mine.write_all(&nonce).unwrap();
    // The same request `ask` gets an answer to, but cat sends it: cat is the last sender now.
    let scratch = tempfile::tempdir().unwrap();
    let frame = scratch.path().join("frame");
    std::fs::write(
        &frame,
        super::helper::encode_request(super::helper::Op::Load, "not-ours", "/x", &[]),
    )
    .unwrap();
    let cat = std::process::Command::new("/bin/cat")
        .arg(&frame)
        .stdout(std::process::Stdio::from(OwnedFd::from(mine.try_clone().unwrap())))
        .status()
        .unwrap();
    assert!(cat.success());
    // Join before reading: Darwin counts a read on our end as use too, which would name us as the last sender again.
    let answered = served.join().unwrap();
    let mut reply = Vec::new();
    mine.read_to_end(&mut reply).unwrap();
    assert!(!answered && reply.is_empty(), "{reply:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn only_a_complete_socket_list_and_swaps_that_all_succeed_let_the_process_go_on() {
    use std::cell::RefCell;
    const SOCKET: i32 = 2; // PROX_FDTYPE_SOCKET
    // proc_pidinfo giving `records`: the bytes it needs when asked, else the records and their bytes.
    let list = |records: Vec<[i32; 2]>| {
        move |buf: Option<&mut [[i32; 2]]>| {
            let bytes = i32::try_from(records.len() * 8).unwrap();
            if let Some(buf) = buf {
                buf[..records.len()].copy_from_slice(&records);
            }
            bytes
        }
    };
    let null = || std::fs::File::open("/dev/null");
    let ok = |_| true;
    let swap_ok = |_, _| true;
    let sockets = || vec![[0, 1], [1, SOCKET], [2, SOCKET], [7, SOCKET], [8, 3]];
    // Every failure ends it: no size, no list, an empty or possibly cut list, a failed close, open or swap.
    assert!(!super::imp::detach_with(|_| -1, ok, swap_ok, null));
    assert!(!super::imp::detach_with(
        |b: Option<&mut [[i32; 2]]>| if b.is_some() { -1 } else { 8 },
        ok,
        swap_ok,
        null
    ));
    assert!(!super::imp::detach_with(
        |b: Option<&mut [[i32; 2]]>| if b.is_some() { 0 } else { 8 },
        ok,
        swap_ok,
        null
    ));
    let full = |b: Option<&mut [[i32; 2]]>| b.map_or(8, |b| i32::try_from(b.len() * 8).unwrap());
    assert!(!super::imp::detach_with(full, ok, swap_ok, null));
    assert!(!super::imp::detach_with(list(sockets()), |_| false, swap_ok, null));
    let gone = || std::fs::File::open("/nonexistent/null");
    assert!(!super::imp::detach_with(list(sockets()), ok, swap_ok, gone));
    assert!(!super::imp::detach_with(list(sockets()), ok, |_, _| false, null));
    // The good case: sockets past stdio are closed, those on it are swapped for one /dev/null, others are left.
    let (closed, swapped, opened) = (RefCell::new(vec![]), RefCell::new(vec![]), RefCell::new(0));
    let open = || {
        *opened.borrow_mut() += 1;
        std::fs::File::open("/dev/null")
    };
    let went_on = super::imp::detach_with(
        list(sockets()),
        |fd| {
            closed.borrow_mut().push(fd);
            true
        },
        |from, to| {
            swapped.borrow_mut().push((from, to));
            true
        },
        open,
    );
    assert!(went_on);
    assert_eq!(*closed.borrow(), [7]);
    let swapped = swapped.borrow();
    assert_eq!(swapped.iter().map(|s| s.1).collect::<Vec<_>>(), [1, 2]);
    assert!(
        swapped[0].0 == swapped[1].0 && swapped[0].0 > 2,
        "one /dev/null for both"
    );
    assert_eq!(*opened.borrow(), 1);
}

/// Whether this run may use the real login Keychain: only with `OVERDESK_REAL_KEYCHAIN=1`, which
/// `scripts/coverage.sh` sets (as for `tests/keychain_helper.rs`).
#[cfg(target_os = "macos")]
fn real_keychain() -> bool {
    std::env::var_os("OVERDESK_REAL_KEYCHAIN").is_some_and(|v| v == "1")
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs OVERDESK_REAL_KEYCHAIN=1"]
fn the_keychain_backend_keeps_replaces_and_forgets_the_device_key_and_a_named_secret() {
    assert!(
        real_keychain(),
        "this test uses the real Keychain: set OVERDESK_REAL_KEYCHAIN=1"
    );
    let dir = std::path::PathBuf::from(format!("/overdesk-keystore-test-{}", std::process::id()));
    let outcome = std::panic::catch_unwind(|| {
        let mut w = Vec::new();
        for name in [None, Some("seed")] {
            assert!(super::imp::load(&dir, name, &mut w).unwrap().is_none());
            super::imp::save(&dir, name, b"one", &mut w).unwrap();
            super::imp::save(&dir, name, b"two", &mut w).unwrap();
            let got = super::imp::load(&dir, name, &mut w).unwrap().unwrap();
            assert_eq!(got.as_slice(), b"two");
            super::imp::delete(&dir, name).unwrap();
            super::imp::delete(&dir, name).unwrap(); // nothing there, nothing to delete
            assert!(super::imp::load(&dir, name, &mut w).unwrap().is_none());
        }
        assert!(w.is_empty(), "the Keychain has nothing to warn about");
    });
    for name in [None, Some("seed")] {
        let _ = super::imp::delete(&dir, name);
    }
    outcome.unwrap();
}

/// An empty secret comes back empty (DPAPI gives no buffer at all for it), and a `key.dpapi` that
/// cannot be read is an error, never "no key".
#[cfg(windows)]
#[test]
fn the_dpapi_backend_keeps_an_empty_secret_and_refuses_an_unreadable_blob() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = Vec::new();
    super::imp::save(dir.path(), Some("empty"), b"", &mut w).unwrap();
    let got = super::imp::load(dir.path(), Some("empty"), &mut w).unwrap();
    assert_eq!(got.as_deref().map(Vec::as_slice), Some(&b""[..]));
    std::fs::create_dir(dir.path().join("key.dpapi")).unwrap(); // a folder cannot be read as a file
    assert!(super::imp::load(dir.path(), None, &mut w).is_err());
}
