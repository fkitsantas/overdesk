use super::*;

#[test]
fn a_poisoned_lock_is_still_taken() {
    let m = std::sync::Arc::new(Mutex::new(1));
    let m2 = m.clone();
    let _ = std::thread::spawn(move || {
        let _held = m2.lock().unwrap();
        panic!("poison it");
    })
    .join();
    assert!(m.is_poisoned());
    *m.relock() += 1;
    assert_eq!(*m.relock(), 2);
}
