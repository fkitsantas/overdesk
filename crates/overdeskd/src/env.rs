// SPDX-License-Identifier: AGPL-3.0-only
//! What the daemon learns from the environment: where it keeps its state and which OS it is.

use std::path::PathBuf;

use overdesk_net::store::Store;
use overdesk_net::transport::{Identity, NetError};
use overdesk_proto::{Os, log};

/// There is no folder to keep pairings in: neither `OVERDESK_HOME` nor the user's home is set. Its
/// text is a sentence for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoHome;

impl std::fmt::Display for NoHome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Overdesk can't find your home folder to keep its settings in. Set OVERDESK_HOME to a folder and start it again.")
    }
}

/// Where the identity and pinned peers live: `OVERDESK_HOME`, or the per-OS default: `Overdesk Data`
/// under `LOCALAPPDATA` on Windows (local, so a roaming profile never copies the identity to another
/// computer; beside, not inside, the install folder, which updates back up and restore), under `HOME`
/// elsewhere. On Windows an older `Overdesk` folder under `APPDATA`, `HOME` or `USERPROFILE` is kept
/// in use while the new one does not exist, so earlier pairings survive. The one definition, shared
/// by the app and the command-line daemon so both find the same pairings.
///
/// # Errors
///
/// [`NoHome`] if neither `OVERDESK_HOME` nor the user's home folder is set: pairings are never put
/// in a shared folder such as the temp one.
pub fn try_store_dir() -> Result<PathBuf, NoHome> {
    let old = [
        std::env::var_os("APPDATA"),
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")),
    ];
    store_dir_from(
        this_os(),
        std::env::var_os("OVERDESK_HOME"),
        std::env::var_os(if cfg!(windows) { "LOCALAPPDATA" } else { "HOME" }),
        &old,
    )
    .ok_or(NoHome)
}

/// [`try_store_dir`] for callers that cannot go on without it.
///
/// # Panics
///
/// With the [`NoHome`] sentence if there is no folder; programs call [`try_store_dir`] first and
/// show that sentence instead.
pub fn store_dir() -> PathBuf {
    try_store_dir().unwrap_or_else(|e| panic!("{e}"))
}

/// [`try_store_dir`] with the environment passed in (`old_homes` hold where Windows once kept it);
/// `None` without either variable. Never the temp or working folder, so pairings are not
/// scattered around the disk or left readable by others.
fn store_dir_from(
    os: Os,
    overridden: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    old_homes: &[Option<std::ffi::OsString>],
) -> Option<PathBuf> {
    if let Some(dir) = overridden.filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    let home = PathBuf::from(home.filter(|h| !h.is_empty())?);
    Some(match os {
        Os::MacOs => home.join("Library/Application Support/Overdesk"),
        Os::Windows => {
            let old = old_homes.iter().flatten().filter(|h| !h.is_empty());
            prefer_existing_old(
                home.join("Overdesk Data"),
                old.map(|h| PathBuf::from(h).join("Overdesk")),
            )
        }
        Os::Linux | Os::Android => home.join(".overdesk"),
    })
}

/// `new`, unless it does not exist yet and one of the `old` folders (the first) holds a device
/// identity (`cert.der`): the user's pairings are there, and an unrelated folder of that name is not adopted.
fn prefer_existing_old(new: PathBuf, old: impl IntoIterator<Item = PathBuf>) -> PathBuf {
    if new.exists() {
        return new;
    }
    old.into_iter().find(|o| o.join("cert.der").is_file()).unwrap_or(new)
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
mod tests;
