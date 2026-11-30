// SPDX-License-Identifier: AGPL-3.0-only
//! What the daemon learns from the environment: where it keeps its state and which OS it is.

use std::path::PathBuf;

use overdesk_net::store::Store;
use overdesk_net::transport::{Identity, NetError};
use overdesk_proto::{Os, log};

/// Where the identity and pinned peers live: `OVERDESK_HOME`, or the per-OS default under `APPDATA`
/// on Windows and `HOME` elsewhere (one variable per OS, so a shell and Explorer find the same
/// folder). The one definition, shared by the app and the command-line daemon so both find the same
/// pairings.
///
/// # Panics
///
/// If neither `OVERDESK_HOME` nor the user's home folder is set: pairings are never put in a shared
/// folder such as the temp one, so the program cannot run without a place of its own.
pub fn store_dir() -> PathBuf {
    store_dir_from(
        std::env::var_os("OVERDESK_HOME"),
        std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" }),
    )
    .expect("Overdesk needs a home folder: set HOME (APPDATA on Windows) or OVERDESK_HOME")
}

/// [`store_dir`] with the environment passed in; `None` without either variable. Never the temp
/// or working folder, so pairings are not scattered around the disk or left readable by others.
fn store_dir_from(overridden: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(dir) = overridden.filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    let home = PathBuf::from(home.filter(|h| !h.is_empty())?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Overdesk")
    } else if cfg!(windows) {
        home.join("Overdesk")
    } else {
        home.join(".overdesk")
    })
}

/// [`Store::identity`], then logs what the key store worked around on the way. The one place
/// the daemon, the apps and the tools load their identity, so a legacy-key problem is never
/// silent. Blocking, like `identity`.
///
/// # Errors
///
/// As [`Store::identity`].
pub fn load_identity(store: &Store) -> Result<Identity, NetError> {
    let identity = store.identity();
    store.take_warnings().into_iter().for_each(log::warn);
    identity
}

/// The key chord that always takes control back on `os`.
pub const fn escape_chord(os: Os) -> &'static str {
    match os {
        Os::MacOs => "Ctrl+Option+Cmd+Esc",
        Os::Windows | Os::Linux | Os::Android => "Ctrl+Alt+Win+Esc",
    }
}

/// The operating system this build runs on, as announced to peers. The BSDs announce
/// `Linux`: the wire enum is closed (a peer that does not know a new variant cannot decode the
/// hello at all), and the BSD desktops share Linux's PC keyboard conventions.
pub fn this_os() -> Os {
    os_of(std::env::consts::OS)
}

/// [`this_os`] for a named `std::env::consts::OS`.
fn os_of(name: &str) -> Os {
    match name {
        "windows" => Os::Windows,
        "macos" => Os::MacOs,
        _ => Os::Linux,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bsds_announce_linux_on_the_wire() {
        for (name, os) in [
            ("macos", Os::MacOs),
            ("windows", Os::Windows),
            ("linux", Os::Linux),
            ("freebsd", Os::Linux),
            ("openbsd", Os::Linux),
        ] {
            assert_eq!(os_of(name), os, "{name}");
        }
    }

    #[test]
    fn store_dir_prefers_the_override_and_never_falls_back_to_a_shared_folder() {
        let dir = |o: Option<&str>, h: Option<&str>| store_dir_from(o.map(Into::into), h.map(Into::into));
        assert_eq!(dir(Some("/x"), Some("/home/a")), Some(PathBuf::from("/x")));
        assert!(dir(None, Some("/home/a")).unwrap().starts_with("/home/a"));
        assert_eq!(dir(None, None), None);
        assert_eq!(dir(Some(""), Some("")), None, "empty variables count as unset");
    }
}
