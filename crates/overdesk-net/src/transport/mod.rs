// SPDX-License-Identifier: AGPL-3.0-only
//! One QUIC connection per peer pair: a reliable control stream plus motion datagrams,
//! over mutual TLS 1.3 with self-signed device certificates.
//!
//! - `error`: [`NetError`] and the wire codes of [`CloseReason`].
//! - `gate`: who is served the real certificate, and the keyed server name that earns it.
//! - `identity`: [`Identity`] and the verifier that leaves trust to the pinned fingerprint.
//! - `node`: [`Node`], dialing and accepting under the handshake caps.
//! - `link`: [`Link`], the authenticated connection and its frame IO.
//! - `halves`: [`LinkTx`], [`LinkRx`], [`Closer`] and the motion and transfer handles.

mod error;
mod gate;
mod halves;
mod identity;
mod link;
mod node;

/// The TLS crypto provider every Overdesk link uses: *ring*, as quinn, rcgen and the keys are built on it.
// shortcut: rustls 0.23.48 deprecates ring for lacking post-quantum key exchange; move to aws-lc-rs
// (a C build, harder Android/BSD cross builds) when the owner approves that dependency.
#[expect(
    deprecated,
    reason = "ring has no post-quantum key exchange; aws-lc-rs needs owner approval"
)]
pub(crate) fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub use error::{CloseReason, NetError};
#[doc(hidden)]
pub use error::{closed, io};
pub use gate::{Gate, dial_name, knows};
pub use halves::{Closer, LinkRx, LinkTx, MotionRx, MotionSender, TransferOpener, TransferRx, TransferWriter};
pub use identity::Identity;
pub use link::{Link, Role};
#[doc(hidden)]
pub use node::{
    Acceptor, Admission, HANDSHAKE_GRACE, HANDSHAKE_TIMEOUT, MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP, MAX_UNPAIRED,
    MAX_UNPAIRED_PER_IP, Slot, accept_admitted, close_endpoint, connect_on, connect_paired_on, endpoint_configs,
    endpoint_configs_gated, finish_incoming,
};
pub use node::{Node, SETUP_TIMEOUT};
