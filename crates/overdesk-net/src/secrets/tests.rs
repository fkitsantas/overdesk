use super::*;

#[test]
fn the_store_keeps_replaces_and_forgets_a_secret_through_the_trait() {
    let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let dir = base.join(format!("overdesk-secrets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store: &dyn SecretStore = &Store::open(&dir).unwrap();
    assert_eq!(store.load("s").unwrap(), None);
    store.save("s", b"one").unwrap();
    store.save("s", b"two").unwrap();
    assert_eq!(
        store.load("s").unwrap().as_deref().map(Vec::as_slice),
        Some(&b"two"[..])
    );
    // Linux reports a missing Secret Service (a headless box) on delete even though the file store is gone.
    let gone = store.delete("s");
    if cfg!(not(free_unix)) {
        gone.unwrap();
        assert_eq!(store.load("s").unwrap(), None);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn random_bytes_differ_between_calls() {
    let (a, b) = (random::<32>().unwrap(), random::<32>().unwrap());
    assert_ne!(a, b, "two draws of 256 bits never match");
    assert_eq!(random::<0>(), Some([]));
}

#[test]
fn the_memory_store_keeps_replaces_and_forgets_a_secret() {
    let store = MemoryStore::default();
    assert_eq!(store.load("s").unwrap(), None);
    store.save("s", b"one").unwrap();
    store.save("s", b"two").unwrap();
    assert_eq!(
        store.load("s").unwrap().as_deref().map(Vec::as_slice),
        Some(&b"two"[..])
    );
    store.delete("s").unwrap();
    assert_eq!(store.load("s").unwrap(), None);
    store.delete("s").unwrap();
}
