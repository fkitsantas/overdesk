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

/// The TLS crypto provider every Overdesk link uses: aws-lc-rs, offering only the hybrid post-quantum key
/// exchange (X25519MLKEM768) and, for a peer without it, plain X25519. Both ends are Overdesk, so a link
/// recorded today cannot be decrypted later with a quantum computer.
pub(crate) fn provider() -> rustls::crypto::CryptoProvider {
    use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
    rustls::crypto::CryptoProvider {
        kx_groups: vec![kx_group::X25519MLKEM768, kx_group::X25519],
        ..default_provider()
    }
}

pub use error::{CloseReason, NetError};
#[doc(hidden)]
pub use error::{closed, io};
pub use gate::{Gate, dial_name, knows, knows_v4};
pub use halves::{Closer, LinkRx, LinkTx, MotionRx, MotionSender, TransferOpener, TransferRx, TransferWriter};
pub use identity::Identity;
pub use link::{Link, Role};
#[doc(hidden)]
pub use node::{
    Acceptor, Admission, HANDSHAKE_GRACE, HANDSHAKE_TIMEOUT, MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP, MAX_UNPAIRED,
    MAX_UNPAIRED_PER_IP, Slot, accept_admitted, close_endpoint, connect_on, connect_paired_on, endpoint_configs_gated,
    finish_incoming,
};
pub use node::{Node, SETUP_TIMEOUT};
