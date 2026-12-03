// SPDX-License-Identifier: AGPL-3.0-only
//! The nearby list as it is on screen: a device that appears fades in, one that goes stays
//! (fading out, with no buttons) until it is gone, so the list never jumps without a cue.

use std::time::Duration;

use iced::time::Instant;
use overdeskd::controller::NearbyDevice;

use crate::motion;

/// How long a device that left stays on screen, fading: a little over the fade itself.
pub const STAY: Duration = Duration::from_millis(220);

/// One device on the list.
#[derive(Debug, PartialEq)]
pub struct Listed {
    /// The device, as last heard.
    pub dev: NearbyDevice,
    /// When it appeared, or when it left.
    pub since: Instant,
    /// Whether it has left the network and is only fading out.
    pub leaving: bool,
}

/// Brings `shown` in line with the devices `nearby` now, in their order. A new device fades in
/// from `now` (at once when `!animate`); one that left stays, in place, fading out. Returns whether
/// anyone is leaving, so the caller sweeps once they are gone. Does nothing when nothing changed.
pub fn reconcile(shown: &mut Vec<Listed>, nearby: &[NearbyDevice], now: Instant, animate: bool) -> bool {
    shown.retain(|l| !l.leaving || motion::busy(motion::reduced(), l.since, now));
    if shown.len() == nearby.len() && shown.iter().zip(nearby).all(|(l, d)| !l.leaving && l.dev == *d) {
        return false;
    }
    let settled = now.checked_sub(STAY).unwrap_or(now);
    let old = std::mem::take(shown);
    let mut next: Vec<Listed> = nearby
        .iter()
        .map(|d| {
            let since = match old.iter().find(|l| l.dev.id == d.id) {
                Some(l) if !l.leaving => l.since,
                _ if animate && !motion::reduced() => now,
                _ => settled,
            };
            Listed {
                dev: d.clone(),
                since,
                leaving: false,
            }
        })
        .collect();
    if animate && !motion::reduced() {
        for (i, mut l) in old.into_iter().enumerate() {
            if nearby.iter().any(|d| d.id == l.dev.id) {
                continue;
            }
            if !l.leaving {
                (l.since, l.leaving) = (now, true);
            }
            next.insert(i.min(next.len()), l);
        }
    }
    *shown = next;
    shown.iter().any(|l| l.leaving)
}

#[cfg(test)]
mod tests;
