// SPDX-License-Identifier: AGPL-3.0-only
//! The Overdesk daemon: wires capture, the network and injection to the Desk engine.
//! The operating system is reached only through [`Platform`]; [`native`] holds the real
//! adapters and `main.rs` (or the app) picks one.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
mod clipboard;
pub mod controller;
mod env;
pub mod gestures;
#[cfg(any(target_os = "macos", windows, free_unix))]
pub mod native;
mod platform;
mod rearrange;
mod redact;
mod run;
mod session;
mod task;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[doc(hidden)]
pub use clipboard::{
    CLIPBOARD_TOO_LARGE, READ_RETRIES, READ_RETRY_AFTER, WATCHER_RECHECK, baseline, change_count, private_start,
    proven, read_checked_unless, rebase, retrying,
};
pub use clipboard::{ClipboardSync, LatestWriter, Pacer, WRITE_EVERY, clipboard_moved, poll_interval};
pub use controller::Side;
#[doc(hidden)]
pub use controller::forward_notices;
pub use env::{NoHome, escape_chord, load_identity, store_dir, this_os, try_store_dir};
pub use overdesk_core::arrange::{Block, PlaceError, Placement};
pub use overdesk_core::engine::Mode;
pub use overdesk_core::synergy;
pub use overdesk_net::discovery::vpn_active;
pub use overdesk_net::session::Me;
pub use overdesk_net::session::PeerHello;
pub use overdesk_platform::os_version;
pub use overdesk_platform::text::KeyChar;
pub use platform::{Clipboard, MAX_IMAGE_BYTES, Platform};
pub use redact::redact_action;
#[doc(hidden)]
pub use run::Cleanup;
#[doc(hidden)]
pub use run::SEND_TIMEOUT;
#[doc(hidden)]
pub use run::ended_by;
#[doc(hidden)]
pub use run::next_local;
#[cfg(feature = "testing")]
pub use run::run_with;
#[cfg(feature = "testing")]
pub use run::run_with_send_timeout;
pub use run::{DISPLAY_EVERY, Ended, Layout, changed_twice, to_local};
#[doc(hidden)]
pub use session::introduce_with;
pub use session::{Admit, AdmitFuture, Arrangement, DaemonError, Session, establish, introduce};
#[doc(hidden)]
pub use task::AbortOnDrop;
