// SPDX-License-Identifier: AGPL-3.0-only
//! The one lock policy: a poisoned lock is still taken (defined in `overdesk-proto`, so the crates
//! below this one share it).

pub use overdesk_proto::sync::Relock;
