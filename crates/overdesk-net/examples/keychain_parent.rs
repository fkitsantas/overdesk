// SPDX-License-Identifier: AGPL-3.0-only
//! Both the parent and the Keychain helper of `tests/keychain_helper.rs`: saves, loads and deletes
//! one secret in a scratch store folder (the first argument) through the helper process.

use overdesk_net::store::{Store, keychain_helper_main};

/// Prints `ok` when the secret survived a round trip through the helper and was removed again.
fn main() {
    keychain_helper_main(); // a helper child (same executable, this process its parent) ends here
    // With the `test-keystore` feature (a workspace test run turns it on) the store is a file; these
    // checks are about the Keychain itself.
    #[cfg(feature = "test-keystore")]
    overdesk_net::store::use_real_keystore();
    let dir = std::env::args().nth(1).expect("scratch store folder");
    let store = Store::open(dir).unwrap();
    store.save_secret("probe", b"secret bytes").unwrap();
    let got = store.load_secret("probe").unwrap();
    store.delete_secret("probe").unwrap();
    assert_eq!(got.as_deref(), Some(&b"secret bytes"[..]));
    assert_eq!(store.load_secret("probe").unwrap(), None);
    println!("ok");
}
