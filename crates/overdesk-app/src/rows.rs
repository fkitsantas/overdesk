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
    shown.retain(|l| !l.leaving || motion::busy(l.since, now));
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
mod tests {
    use super::*;
    use overdesk_proto::{Os, PeerId};

    /// A device named `n`.
    fn dev(n: u8) -> NearbyDevice {
        NearbyDevice {
            id: PeerId([n; 16]),
            name: format!("PC {n}"),
            os: Os::Windows,
            address: "192.168.1.2:24801".parse().unwrap(),
            paired: false,
        }
    }

    #[test]
    fn a_new_device_fades_in_and_a_gone_one_stays_fading_in_place() {
        let t0 = Instant::now();
        let mut shown = Vec::new();
        assert!(!reconcile(&mut shown, &[dev(1), dev(2)], t0, false));
        assert!(
            shown.iter().all(|l| !motion::busy(l.since, t0)),
            "the first list is not animated"
        );
        let t1 = t0 + Duration::from_secs(5);
        assert!(!reconcile(&mut shown, &[dev(1), dev(2), dev(3)], t1, true));
        assert!(motion::busy(shown[2].since, t1) && !motion::busy(shown[0].since, t1));
        let t2 = t1 + Duration::from_secs(5);
        assert!(reconcile(&mut shown, &[dev(1), dev(3)], t2, true), "someone is leaving");
        assert_eq!(
            shown.iter().map(|l| l.leaving).collect::<Vec<_>>(),
            [false, true, false]
        );
        let t3 = t2 + STAY;
        reconcile(&mut shown, &[dev(1), dev(3)], t3, true);
        assert_eq!(shown.len(), 2, "gone once it has faded");
    }

    #[test]
    fn an_unchanged_list_is_left_alone() {
        let t0 = Instant::now();
        let mut shown = Vec::new();
        reconcile(&mut shown, &[dev(1)], t0, false);
        let since = shown[0].since;
        reconcile(&mut shown, &[dev(1)], t0 + Duration::from_secs(1), true);
        assert_eq!(shown[0].since, since);
    }
}
