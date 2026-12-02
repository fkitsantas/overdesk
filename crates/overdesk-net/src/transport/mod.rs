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

pub use error::{CloseReason, NetError};
#[doc(hidden)]
pub use error::{closed, io};
pub use gate::{Gate, dial_name, knows};
pub use halves::{Closer, LinkRx, LinkTx, MotionRx, MotionSender, TransferOpener, TransferRx, TransferWriter};
pub use identity::Identity;
pub use link::{Link, Role};
#[doc(hidden)]
pub use node::{
    Acceptor, Admission, HANDSHAKE_TIMEOUT, MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP,
    Slot, accept_admitted, close_endpoint, connect_on, connect_paired_on, endpoint_configs, endpoint_configs_gated,
    endpoint_on, finish_incoming,
};
pub use node::{Node, SETUP_TIMEOUT};
