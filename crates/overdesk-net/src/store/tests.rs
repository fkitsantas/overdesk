use super::*;

#[test]
fn key_matches_cert_parses_once_and_tells_mismatch_from_unusable() {
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let ((cert_a, key_a), (_, key_b)) = (a.to_der(), b.to_der());
    assert!(matches!(key_matches_cert(&cert_a, &key_a), Ok(true)));
    assert!(matches!(key_matches_cert(&cert_a, &key_b), Ok(false)));
    assert!(matches!(key_matches_cert(&cert_a, b"junk"), Err(NetError::Tls(_))));
}

thread_local! {
    /// The scratch folders of this test: the test's thread ends with the test, passed or failed, and removes them.
    static SCRATCH: std::cell::RefCell<Vec<tempfile::TempDir>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A fresh store path (not created yet) in a private folder with a random name; also the Keychain account on macOS.
fn temp_dir(name: &str) -> PathBuf {
    let scratch = tempfile::Builder::new()
        .prefix(&format!("overdesk-store-{name}-"))
        .tempdir()
        .unwrap();
    // Canonical, because `Store::open` canonicalises and the key store entry is named by it.
    let d = std::fs::canonicalize(scratch.path()).unwrap().join("store");
    SCRATCH.with_borrow_mut(|all| all.push(scratch));
    d
}

/// A delete must succeed (the unit tests use the in-memory key store, which never errors).
fn removed(r: Result<(), NetError>) {
    r.unwrap();
}

/// Removes the protected key entry and the directory.
fn cleanup(dir: PathBuf) {
    removed(keystore::delete(&dir, None));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn secrets_round_trip_replace_and_delete_apart_from_the_identity() {
    let dir = temp_dir("secret");
    let store = Store::open(&dir).unwrap();
    let fp = store.identity().unwrap().fingerprint();
    assert_eq!(store.load_secret("seed-a").unwrap(), None);
    store.save_secret("seed-a", b"one").unwrap();
    store.save_secret("seed-b", b"two").unwrap();
    store.save_secret("seed-a", b"three").unwrap();
    assert_eq!(store.load_secret("seed-a").unwrap().as_deref(), Some(&b"three"[..]));
    assert_eq!(store.load_secret("seed-b").unwrap().as_deref(), Some(&b"two"[..]));
    // Reopened (as after a restart) and next to an untouched identity.
    let again = Store::open(&dir).unwrap();
    assert_eq!(again.load_secret("seed-b").unwrap().as_deref(), Some(&b"two"[..]));
    assert_eq!(again.identity().unwrap().fingerprint(), fp);
    removed(again.delete_secret("seed-a"));
    removed(again.delete_secret("seed-a")); // already gone: fine
    assert_eq!(again.load_secret("seed-a").unwrap(), None);
    assert_eq!(again.load_secret("seed-b").unwrap().as_deref(), Some(&b"two"[..]));
    removed(again.delete_secret("seed-b"));
    cleanup(dir);
}

#[test]
fn unpin_removes_only_that_fingerprint() {
    let dir = temp_dir("unpin");
    let store = Store::open(&dir).unwrap();
    store.pin([1; 32]).unwrap();
    store.pin([2; 32]).unwrap();
    assert!(!store.unpin(PeerId([3; 16])).unwrap(), "not pinned: fine");
    assert!(store.unpin(PeerId([1; 16])).unwrap());
    assert_eq!(store.pins().unwrap(), BTreeSet::from([[2; 32]]));
    assert!(store.unpin(PeerId([2; 16])).unwrap());
    assert!(store.pins().unwrap().is_empty());
    cleanup(dir);
}

#[test]
fn secret_names_cannot_escape_the_directory() {
    let dir = temp_dir("secret-name");
    let store = Store::open(&dir).unwrap();
    for bad in ["", "../x", "a/b", "A", "x.y", &"n".repeat(65)] {
        assert!(store.save_secret(bad, b"x").is_err(), "{bad:?}");
        assert!(store.load_secret(bad).is_err());
        assert!(store.delete_secret(bad).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "uses the real login Keychain; run with --ignored on a test machine"]
fn identity_survives_restart() {
    assert!(
        std::env::var_os("OVERDESK_REAL_KEYCHAIN").is_some_and(|v| v == "1"),
        "this test uses the real keyring: set OVERDESK_REAL_KEYCHAIN=1"
    );
    keystore::use_real();
    let dir = temp_dir("id");
    /// Removes the real entry even when an assertion fails.
    struct Entry(PathBuf);
    impl Drop for Entry {
        fn drop(&mut self) {
            let _ = keystore::delete(&self.0, None);
        }
    }
    let _entry = Entry(dir.clone());
    let first = Store::open(&dir).unwrap().identity().unwrap().fingerprint();
    let again = Store::open(&dir).unwrap().identity().unwrap().fingerprint();
    assert_eq!(first, again);
    // The real store may report a missing Secret Service on Linux; `Entry` removes the key best-effort.
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn an_existing_folder_keeps_its_mode_and_a_new_one_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("existing");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    Store::open(&dir).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode(&dir),
        0o755,
        "a folder that was already there is not the store's to chmod"
    );
    let fresh = dir.join("fresh");
    Store::open(&fresh).unwrap();
    assert_eq!(mode(&fresh), 0o700);
    cleanup(dir);
}

#[test]
fn separate_handles_on_one_directory_neither_split_the_identity_nor_lose_pins() {
    let dir = temp_dir("race");
    let stores: Vec<Store> = (0..4).map(|_| Store::open(&dir).unwrap()).collect();
    let fps: Vec<_> = std::thread::scope(|sc| {
        let hs: Vec<_> = stores
            .iter()
            .enumerate()
            .map(|(i, st)| {
                sc.spawn(move || {
                    let fp = st.identity().unwrap().fingerprint();
                    st.pin([i as u8; 32]).unwrap();
                    fp
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(fps.iter().all(|f| *f == fps[0]));
    assert_eq!(stores[0].pins().unwrap().len(), 4);
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn directory_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("perm");
    Store::open(&dir).unwrap().identity().unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    // The test key store keeps keys in memory, so write a key.der the way the file backend does.
    write_private(&dir.join("key.der"), b"k").unwrap();
    assert_eq!(mode(&dir.join("key.der")), 0o600);
    cleanup(dir);
}

#[test]
fn cert_without_its_key_is_an_error_and_is_never_regenerated() {
    let dir = temp_dir("nokey");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    let cert = std::fs::read(s.dir.join("cert.der")).unwrap();
    removed(keystore::delete(&s.dir, None));
    assert!(s.identity().is_err());
    assert_eq!(std::fs::read(s.dir.join("cert.der")).unwrap(), cert);
    cleanup(dir);
}

#[test]
fn a_key_for_another_certificate_is_refused() {
    let dir = temp_dir("mismatch");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    keystore::save(&s.dir, None, &Identity::generate().unwrap().to_der().1, &mut Vec::new()).unwrap();
    assert!(matches!(s.identity(), Err(NetError::Tls(_))));
    cleanup(dir);
}

#[test]
fn unreadable_cert_is_an_error_not_absent() {
    let dir = temp_dir("certdir");
    let s = Store::open(&dir).unwrap();
    std::fs::create_dir(s.dir.join("cert.der")).unwrap(); // reading a directory fails, not NotFound
    assert!(s.identity().is_err());
    std::fs::remove_dir(s.dir.join("cert.der")).unwrap();
    cleanup(dir);
}

#[test]
fn an_oversized_pins_file_is_an_error_not_a_truncation() {
    let dir = temp_dir("bigpins");
    let s = Store::open(&dir).unwrap();
    std::fs::write(s.dir.join("pins.txt"), vec![b'a'; MAX_PINS_BYTES as usize + 1]).unwrap();
    assert!(s.read_pins().is_err());
    cleanup(dir);
}

#[test]
fn a_non_utf8_byte_spoils_only_its_own_line_and_the_error_names_the_file() {
    let dir = temp_dir("lossy");
    let s = Store::open(&dir).unwrap();
    let mut text = format!("{}\n", hex(&[5; 32])).into_bytes();
    text.extend_from_slice(b"\xff\xfe junk\n");
    std::fs::write(s.dir.join("pins.txt"), text).unwrap();
    assert_eq!(s.pins().unwrap(), BTreeSet::from([[5; 32]]));
    std::fs::write(s.dir.join("pins.txt"), vec![b'a'; MAX_PINS_BYTES as usize + 1]).unwrap();
    assert!(s.pins().unwrap_err().to_string().contains("pins.txt"));
    cleanup(dir);
}

#[test]
fn open_sweeps_old_crash_leftovers_and_only_those() {
    let dir = temp_dir("sweep");
    let s = Store::open(&dir).unwrap();
    s.pin([1; 32]).unwrap(); // makes `.lock`
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let make = |name: &str, aged: bool| {
        let p = dir.join(name);
        std::fs::write(&p, b"k").unwrap();
        if aged {
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
    };
    make("key.der.123.4.tmp", true);
    make("key.der.123.5.tmp", false); // maybe a live writer
    make("notes.tmp", true);
    make("key.der.x.4.tmp", true);
    Store::open(&dir).unwrap();
    let left: BTreeSet<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert_eq!(
        left,
        ["key.der.123.5.tmp", "key.der.x.4.tmp", "notes.tmp"]
            .map(String::from)
            .into()
    );
    cleanup(dir);
}

#[test]
fn open_canonicalises_the_directory() {
    let dir = temp_dir("canon");
    let spelled = dir.join("sub").join("..");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let s = Store::open(&spelled).unwrap();
    assert_eq!(s.dir, std::fs::canonicalize(&dir).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_pins_are_all_kept_and_leave_no_temp_files() {
    let dir = temp_dir("racepins");
    let s = std::sync::Arc::new(Store::open(&dir).unwrap());
    let threads: Vec<_> = (0..8u8)
        .map(|i| {
            let s = s.clone();
            std::thread::spawn(move || s.pin([i; 32]).unwrap())
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
    assert_eq!(s.pins().unwrap().len(), 8);
    assert!(
        std::fs::read_dir(&s.dir)
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp"))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_key_entry_is_an_error_not_a_panic() {
    let dir = temp_dir("badkey");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    keystore::save(&dir, None, b"junk", &mut Vec::new()).unwrap();
    assert!(s.identity().is_err());
    cleanup(dir);
}

#[cfg(windows)]
#[test]
fn corrupt_dpapi_blob_is_an_error_not_a_panic() {
    keystore::use_real(); // DPAPI itself: the in-memory test store never reads key.dpapi
    let dir = temp_dir("baddpapi");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    std::fs::write(dir.join("key.dpapi"), b"not a blob").unwrap();
    assert!(s.identity().is_err());
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn pins_in_a_folder_others_can_write_are_not_loaded_and_not_rewritten() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("openpins");
    let s = Store::open(&dir).unwrap();
    s.pin([7; 32]).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
    let e = s
        .pins()
        .expect_err("an error, so the caller reports it and never caches an empty set");
    assert!(e.to_string().contains("chmod -R go-w '"), "{e}");
    assert!(s.pin([9; 32]).is_err() && s.unpin(PeerId([7; 16])).is_err());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(s.pins().unwrap(), BTreeSet::from([[7; 32]]), "nothing was lost");
    std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(s.pins().is_err());
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn an_own_store_that_others_can_only_read_is_made_private_and_its_pins_load() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("tighten");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    s.pin([7; 32]).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let again = Store::open(&dir).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&dir), mode(&dir.join("pins.txt"))), (0o700, 0o600));
    assert_eq!(again.pins().unwrap(), BTreeSet::from([[7; 32]]));
    assert!(again.take_warnings().is_empty());
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn a_pins_file_swapped_for_a_fifo_in_a_folder_others_can_write_never_hangs_the_open() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("fifo");
    Store::open(&dir).unwrap().identity().unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    let made = std::process::Command::new("mkfifo").arg(dir.join("pins.txt")).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo is part of every Unix");
    let d = dir.clone();
    let (done, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(Store::open(&d).is_ok()));
    assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "open hung");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn a_store_others_can_write_stays_refused_and_untouched() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    for (dir_mode, pins_mode) in [(0o775, 0o600), (0o700, 0o660), (0o755, 0o666)] {
        let dir = temp_dir("tighten-writable");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        s.pin([7; 32]).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(dir_mode)).unwrap();
        std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(pins_mode)).unwrap();
        let again = Store::open(&dir).unwrap();
        assert_eq!((mode(&dir), mode(&dir.join("pins.txt"))), (dir_mode, pins_mode));
        assert!(again.pins().is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        cleanup(dir);
    }
}

#[cfg(unix)]
#[test]
fn a_lock_swapped_for_a_fifo_in_a_folder_others_can_write_never_hangs_the_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("fifolock");
    Store::open(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
    let made = std::process::Command::new("mkfifo").arg(dir.join(".lock")).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo is part of every Unix");
    let d = dir.clone();
    let (done, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let s = Store::open(&d).unwrap();
        done.send(None).unwrap();
        done.send(s.identity().err()).unwrap();
    });
    let wait = std::time::Duration::from_secs(5);
    assert!(rx.recv_timeout(wait).is_ok(), "open hung");
    let refusal = rx.recv_timeout(wait).expect("identity hung").expect("refused");
    assert!(refusal.to_string().contains("chmod -R go-w '"), "{refusal}");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn a_fifo_left_as_the_lock_in_a_private_folder_is_refused_and_never_hangs() {
    let dir = temp_dir("fifoleft");
    Store::open(&dir).unwrap();
    let made = std::process::Command::new("mkfifo").arg(dir.join(".lock")).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo is part of every Unix");
    let d = dir.clone();
    let (done, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let s = Store::open(&d).unwrap();
        done.send(None).unwrap();
        done.send(s.identity().err()).unwrap();
    });
    let wait = std::time::Duration::from_secs(5);
    assert!(rx.recv_timeout(wait).is_ok(), "open hung");
    let refusal = rx.recv_timeout(wait).expect("identity hung").expect("refused");
    assert!(refusal.to_string().contains("not a normal file"), "{refusal}");
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn a_fifo_left_as_a_store_file_in_a_private_folder_is_refused_and_never_hangs() {
    let dir = temp_dir("fifofiles");
    Store::open(&dir).unwrap();
    for file in ["cert.der", "pins.txt"] {
        // Its own mode, or a umask of 002 has it refused as writable by others before it is read.
        let made = std::process::Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(dir.join(file))
            .status();
        assert!(made.is_ok_and(|s| s.success()), "mkfifo is part of every Unix");
        let d = dir.clone();
        let (done, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let s = Store::open(&d).unwrap();
            done.send(if file == "cert.der" {
                s.identity().err()
            } else {
                s.pins().err()
            })
        });
        let refusal = rx.recv_timeout(std::time::Duration::from_secs(5));
        let refusal = refusal.expect("a store file hung").expect("refused");
        assert!(refusal.to_string().contains("not a normal file"), "{refusal}");
        std::fs::remove_file(dir.join(file)).unwrap();
    }
    // A link to a plain file is an honest store.
    Store::open(&dir).unwrap().identity().unwrap();
    std::fs::rename(dir.join("cert.der"), dir.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("cert.der")).unwrap();
    Store::open(&dir).unwrap().identity().unwrap();
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn the_identity_in_a_folder_others_can_write_is_refused_and_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("openidentity");
    let s = Store::open(&dir).unwrap();
    let fp = s.identity().unwrap().fingerprint();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let Err(e) = s.identity() else {
        panic!("never a key that someone else may have planted");
    };
    assert!(e.to_string().contains("chmod -R go-w '"), "{e}");
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o777);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        s.identity().unwrap().fingerprint(),
        fp,
        "the same identity once private again"
    );
    let cert = dir.join("cert.der");
    std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(s.identity().is_err(), "nor a certificate others can write");
    std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o600)).unwrap();
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn an_open_folder_without_a_certificate_is_not_the_stores_to_chmod() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("nocert");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    Store::open(&dir).unwrap();
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o775);
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn a_linked_pins_file_is_not_blessed_by_tightening_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("linkpins");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    let elsewhere = temp_dir("linkpins-target");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("pins.txt"), "").unwrap();
    std::fs::set_permissions(elsewhere.join("pins.txt"), std::fs::Permissions::from_mode(0o666)).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("pins.txt"), dir.join("pins.txt")).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let again = Store::open(&dir).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o755);
    assert_eq!(mode(&elsewhere.join("pins.txt")), 0o666);
    assert!(again.pins().is_err());
    cleanup(dir);
    cleanup(elsewhere);
}

#[test]
fn the_chmod_hint_survives_a_quote_in_the_path() {
    let text = StoreWarning::PinsOpenToOthers(PathBuf::from("/a'b")).to_string();
    assert!(text.ends_with(r"chmod -R go-w '/a'\''b'"), "{text}");
    let text = StoreWarning::PinsOwnedByOther(PathBuf::from("/a'b")).to_string();
    assert!(text.ends_with(r#"sudo chown -R "$USER" '/a'\''b'"#), "{text}");
}

#[test]
fn pins_round_trip_and_dedupe() {
    let dir = temp_dir("pins");
    let s = Store::open(&dir).unwrap();
    assert!(s.pins().unwrap().is_empty());
    s.pin([7; 32]).unwrap();
    s.pin([7; 32]).unwrap();
    s.pin([9; 32]).unwrap();
    assert_eq!(
        Store::open(&dir).unwrap().pins().unwrap(),
        BTreeSet::from([[7; 32], [9; 32]])
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pairing_key_lives_beside_its_pin_and_goes_with_it() {
    let dir = temp_dir("pinkeys");
    let s = Store::open(&dir).unwrap();
    let (k1, k2) = (PairKey::from_bytes([0xaa; 32]), PairKey::from_bytes([0xbb; 32]));
    s.pin_keyed([1; 32], k1).unwrap();
    s.pin([1; 32]).unwrap(); // a plain pin never drops the key already there
    s.pin([2; 32]).unwrap(); // no key: a pin discovery does not recognise
    s.pin_keyed([3; 32], k1).unwrap();
    s.pin_keyed([3; 32], k2).unwrap(); // pairing again replaces it
    let reopened = Store::open(&dir).unwrap().pin_map().unwrap();
    assert_eq!(
        reopened,
        PinMap::from([([1; 32], Some(k1)), ([2; 32], None), ([3; 32], Some(k2))])
    );
    assert_eq!(s.pins().unwrap().len(), 3);
    assert!(s.unpin(PeerId([1; 16])).unwrap());
    assert!(
        !std::fs::read_to_string(dir.join("pins.txt"))
            .unwrap()
            .contains(&hex(&[0xaa; 32]))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_pin_lines_are_skipped_and_pinning_still_works() {
    let dir = temp_dir("corrupt");
    let s = Store::open(&dir).unwrap();
    std::fs::write(dir.join("pins.txt"), "not hex\n").unwrap();
    assert!(s.pins().unwrap().is_empty());
    s.pin([5; 32]).unwrap();
    assert_eq!(s.pins().unwrap(), BTreeSet::from([[5; 32]]));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_write_that_cannot_rename_fails_and_leaves_no_temporary_file() {
    let dir = temp_dir("write-refused");
    std::fs::create_dir_all(dir.join("key.der").join("x")).unwrap();
    assert!(write_private(&dir.join("key.der"), b"k").is_err());
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["key.der"], "the temporary file is gone");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_write_whose_folder_cannot_be_synced_still_succeeds() {
    use std::os::unix::fs::PermissionsExt;
    // A folder that can be written to but not opened for reading: only the folder sync fails.
    let dir = temp_dir("nosync");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
    let written = write_private(&dir.join("k"), b"k");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    written.unwrap();
    assert_eq!(std::fs::read(dir.join("k")).unwrap(), b"k");
    cleanup(dir);
}

#[test]
fn a_file_that_cannot_be_opened_or_read_is_an_error_naming_it_not_an_absent_file() {
    let dir = temp_dir("read-refused");
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    std::fs::write(dir.join("plain"), b"x").unwrap();
    assert_eq!(read_capped(&dir.join("missing"), 9).unwrap(), None);
    // Unix says "not a directory"; Windows says the path is not found, which is rightly read as absent.
    #[cfg(unix)]
    {
        let under_a_file = read_capped(&dir.join("plain").join("x"), 9).unwrap_err().to_string();
        assert!(under_a_file.contains("x:"), "{under_a_file}");
    }
    let a_folder = read_capped(&dir.join("folder"), 9).unwrap_err().to_string();
    assert!(a_folder.contains("folder is not a normal file"), "{a_folder}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_sweep_leaves_everything_while_another_process_holds_the_folder_lock() {
    let dir = temp_dir("sweep-locked");
    let s = Store::open(&dir).unwrap();
    s.pin([1; 32]).unwrap();
    let leftover = dir.join("key.der.123.4.tmp");
    std::fs::write(&leftover, b"k").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&leftover)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    let held = std::fs::OpenOptions::new().write(true).open(dir.join(".lock")).unwrap();
    held.lock().unwrap();
    Store::open(&dir).unwrap();
    assert!(leftover.exists(), "a writer may be using it");
    drop(held);
    Store::open(&dir).unwrap();
    assert!(!leftover.exists(), "swept once the lock is free");
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_listed_is_not_swept_and_does_not_stop_the_open() {
    use std::os::unix::fs::PermissionsExt;
    if effective_uid() == 0 {
        return; // root lists any folder
    }
    let dir = temp_dir("sweep-unlistable");
    let s = Store::open(&dir).unwrap();
    s.pin([1; 32]).unwrap();
    let leftover = dir.join("key.der.123.4.tmp");
    std::fs::write(&leftover, b"k").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&leftover)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
    let opened = Store::open(&dir).map(drop);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    opened.unwrap();
    assert!(leftover.exists(), "an unlistable folder is left alone");
    Store::open(&dir).unwrap();
    assert!(
        !leftover.exists(),
        "the leftover is old enough, so a listable folder sweeps it"
    );
    cleanup(dir);
}

#[cfg(unix)]
#[test]
fn pins_that_belong_to_another_user_are_refused_by_name() {
    let dir = temp_dir("pins-owner");
    let s = Store::open(&dir).unwrap();
    s.pin([1; 32]).unwrap();
    assert!(s.pins_refusal_for(effective_uid()).is_none());
    assert!(matches!(
        s.pins_refusal_for(effective_uid().wrapping_add(1)),
        Some(StoreWarning::PinsOwnedByOther(d)) if d == dir
    ));
    cleanup(dir);
}

/// A private file is created once: a second create finds it and fails, and on Unix it is 0600.
#[test]
fn a_private_file_is_new_and_closed_to_others() {
    let dir = temp_dir("create-private");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("f");
    drop(super::create_private(&file).unwrap());
    assert!(super::create_private(&file).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    cleanup(dir);
}

#[test]
fn key_store_errors_become_key_store_and_others_pass_through() {
    assert!(matches!(key_store(NetError::Io("x".into())), NetError::KeyStore(m) if m == "x"));
    assert!(matches!(key_store(NetError::Tls("t".into())), NetError::Tls(m) if m == "t"));
}

#[cfg(unix)]
#[test]
fn an_unreadable_plain_file_is_an_error_not_a_missing_one() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("unreadable");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("k");
    std::fs::write(&f, b"x").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads anything, so only a refused read proves the branch.
    if std::fs::read(&f).is_err() {
        assert!(matches!(read_plain(&f), Err(NetError::Io(_))));
    }
    assert_eq!(read_plain(&dir.join("none")).unwrap(), None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_file_swapped_between_the_checks_and_the_open_is_never_made_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = temp_dir("tighten-swapped");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    s.pin([7; 32]).unwrap();
    let other = dir.join("other");
    std::fs::write(&other, b"").unwrap();
    let loosen = || {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
    };
    loosen();
    // pins.txt opens as another file: nothing is changed.
    let pins = dir.join("pins.txt");
    tighten_own_store(&dir, |p| {
        std::fs::File::open(if p == pins { other.as_path() } else { p })
    });
    assert_eq!((mode(&dir), mode(&pins)), (0o755, 0o644));
    // The folder opens as another folder: it is left as it is.
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    tighten_own_store(&dir, |p| {
        std::fs::File::open(if p == dir { elsewhere.path() } else { p })
    });
    assert_eq!(mode(&dir), 0o755, "the store folder was not reached");
    assert_eq!(mode(elsewhere.path()), 0o755, "nor the folder swapped in");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    cleanup(dir);
}

#[test]
fn a_certificate_without_its_key_is_a_key_store_error_that_says_how_to_start_over_where_that_helps() {
    let dir = temp_dir("no-key");
    let s = Store::open(&dir).unwrap();
    s.identity().unwrap();
    removed(keystore::delete(&dir, None));
    let Err(NetError::KeyStore(why)) = s.identity() else {
        panic!("a missing key is never replaced by a new identity");
    };
    assert!(why.contains("not regenerating"), "{why}");
    assert_eq!(
        why.contains("delete cert.der and pins.txt"),
        cfg!(target_os = "macos"),
        "only the Keychain names the key by the folder: {why}"
    );
    cleanup(dir);
}

/// The real Secret Service (`scripts/coverage.sh` runs this under an unlocked one): the key and a named secret
/// live there, a file saved while it was out of reach is moved in, and a delete clears both places. It
/// writes to the login keyring, so it runs only on request, and then it fails without a usable service.
#[cfg(free_unix)]
#[test]
#[ignore = "needs OVERDESK_REAL_KEYCHAIN=1"]
fn the_secret_service_keeps_the_key_and_a_secret_and_takes_in_what_files_hold() {
    assert!(
        std::env::var_os("OVERDESK_REAL_KEYCHAIN").is_some_and(|v| v == "1"),
        "this test uses the real keyring: set OVERDESK_REAL_KEYCHAIN=1"
    );
    keystore::use_real();
    let dir = temp_dir("secret-service");
    let s = Store::open(&dir).unwrap();
    let first = s.identity().unwrap();
    if s.take_warnings().contains(&StoreWarning::KeptInFile) {
        let _ = keystore::delete(&dir, None);
        std::fs::remove_dir_all(dir).unwrap();
        panic!("no usable Secret Service: start an unlocked keyring");
    }
    assert!(
        !dir.join("key.der").exists(),
        "the key is in the keyring, not in a file"
    );
    assert_eq!(
        Store::open(&dir).unwrap().identity().unwrap().fingerprint(),
        first.fingerprint()
    );
    // A key.der saved while the keyring was out of reach is moved in, and the file goes.
    removed(keystore::delete(&dir, None));
    write_private(&dir.join("key.der"), &first.to_der().1).unwrap();
    assert_eq!(s.identity().unwrap().fingerprint(), first.fingerprint());
    assert!(!dir.join("key.der").exists(), "moved into the keyring");
    // A named secret, and a newer copy saved to its file meanwhile.
    s.save_secret("seed", b"one").unwrap();
    assert_eq!(s.load_secret("seed").unwrap().as_deref(), Some(&b"one"[..]));
    write_private(&dir.join("secret-seed.bin"), b"two").unwrap();
    assert_eq!(s.load_secret("seed").unwrap().as_deref(), Some(&b"two"[..]));
    assert!(!dir.join("secret-seed.bin").exists(), "moved into the keyring");
    assert_eq!(s.load_secret("seed").unwrap().as_deref(), Some(&b"two"[..]));
    s.delete_secret("seed").unwrap();
    assert_eq!(s.load_secret("seed").unwrap(), None);
    assert!(s.take_warnings().is_empty());
    cleanup(dir);
}

/// A file another process holds without sharing cannot be read, which is an error and not "missing".
#[cfg(windows)]
#[test]
fn a_file_another_process_holds_is_an_error_naming_it() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = temp_dir("held");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pins.txt");
    std::fs::write(&file, b"x").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let refused = read_capped(&file, 10);
    assert!(
        matches!(&refused, Err(NetError::Io(m)) if m.starts_with("pins.txt: ")),
        "{refused:?}"
    );
    drop(held);
    assert_eq!(read_capped(&file, 10).unwrap().as_deref(), Some(&b"x"[..]));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A folder counts as outside the profile only when it lies under none of the roots.
#[test]
fn a_folder_is_outside_the_profile_unless_under_one_of_its_roots() {
    let roots = [PathBuf::from("/users/me/AppData"), PathBuf::from("/users/me")];
    assert!(!outside_profile(Path::new("/users/me/AppData/Overdesk"), &roots));
    assert!(!outside_profile(Path::new("/users/me/code/store"), &roots));
    assert!(outside_profile(Path::new("/srv/store"), &roots));
    assert!(
        outside_profile(Path::new("/users/mellow/store"), &roots),
        "a shared name prefix is not a parent"
    );
    assert!(outside_profile(Path::new("/srv/store"), &[]));
}

#[cfg(unix)]
#[test]
fn a_folder_open_to_group_or_others_is_reported_to_other_programs() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("folder-check");
    std::fs::create_dir_all(&dir).unwrap();
    let set = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    set(0o700);
    assert_eq!(folder_shared_with_others(&dir), None);
    set(0o770);
    assert_eq!(
        folder_shared_with_others(&dir),
        Some(StoreWarning::PinsOpenToOthers(dir.clone()))
    );
    cleanup(dir.clone());
    assert_eq!(
        folder_shared_with_others(&dir),
        None,
        "a folder that is not there passes"
    );
}
