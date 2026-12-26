// SPDX-License-Identifier: AGPL-3.0-only
//! The Overdesk wire types (see `docs/ARCHITECTURE.md`) and the small helpers every crate shares:
//! logging, hex and percent coding, finding the running executable and starting the app again.
//!
//! - Control lane: reliable stream of length-prefixed [`Control`] frames.
//! - Motion lane: unreliable datagrams, one bare [`Motion`] each, newest wins via [`SeqGate`].

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
/// The port a computer listens on, and dials when no port is given.
pub const DEFAULT_PORT: u16 = 24801;

pub mod hex;
pub mod log;
mod rect;
pub mod relaunch;
pub mod sync;

pub use rect::Rect;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Largest width or height, in pixels, a screen announced by a peer or placed on a Desk may have.
pub const MAX_SCREEN_SIDE: u32 = 65_535;

/// The most a peer's Desk may jump ahead of ours in version. An honest peer adds one per edit, so a
/// bigger jump is hostile or broken: a counter near the limit would make every edit of ours lose.
pub const MAX_VERSION_JUMP: u64 = 1 << 20;

/// Wire protocol revision announced in [`Control::Hello`]. Bumped on any change that
/// makes old and new peers decode each other's frames differently, or that a peer must not
/// be spoken to without. Version 2 is the per-monitor Desk: every peer must announce
/// [`FEATURE_ARRANGE`] and send [`Control::Monitors`] right after its `Hello`. Version 3 measures
/// the Desk in native pixels (see [`Rect`]) instead of version 2's DPI-independent units, so the
/// same numbers mean other sizes: an older peer is refused by the `Hello` check on both sides.
/// Optional extras are negotiated with the other
/// `FEATURE_*` bits of [`Control::Hello`], so a peer only sends what the other announced.
pub const PROTOCOL_VERSION: u16 = 3;
/// [`Control::Hello`] feature bit: the peer types [`Control::KeyText`] (an Android TV).
/// A sender must not send `KeyText` to a peer that did not announce it.
pub const FEATURE_KEY_TEXT: u64 = 1;
/// [`Control::Hello`] feature bit: the peer takes [`Control::Lease`] (an opaque statement for the
/// official app). A sender must not send `Lease` to a peer that did not announce it.
pub const FEATURE_LEASE: u64 = 2;
/// [`Control::Hello`] feature bit: the peer maps [`Gesture::TwoFingerDoubleTap`] and
/// [`Gesture::TwoFingerSwipe`] to actions of its own (every build announces it, only the Pro edition acts on them). A sender must not send them
/// to a peer that did not announce it.
pub const FEATURE_GESTURES: u64 = 4;
/// [`Control::Hello`] feature bit: the sender has an Apple Magic Mouse, so its gestures can arrive.
pub const FEATURE_MAGIC_MOUSE: u64 = 8;
/// [`Control::Hello`] feature bit: the sender has a trackpad (built in or Magic Trackpad).
pub const FEATURE_TRACKPAD: u64 = 16;
/// [`Control::Hello`] feature bit: the sender understands [`Control::Lease`].
pub const FEATURE_LEASE_BUILD: u64 = 32;
/// [`Control::Hello`] feature bit: the peer takes [`Control::Monitors`] and mid-session
/// [`Control::Desk`] edits. Mandatory since version 2: a peer that does not announce it is refused.
pub const FEATURE_ARRANGE: u64 = 64;
/// [`Control::Hello`] feature bit: the peer takes [`Control::Phone`]. A sender must not send
/// `Phone` to a peer that did not announce it.
pub const FEATURE_PHONE: u64 = 128;
/// Most bytes a [`Control::Phone`] may carry; larger or empty is rejected on both encode and decode.
pub const MAX_PHONE_LEN: usize = 4096;
/// Most bytes a [`Control::Lease`] may carry; larger is rejected on both encode and decode.
pub const MAX_LEASE_LEN: usize = 1024;
/// Frames above this are rejected before allocating, so a peer cannot exhaust memory.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;
/// Size in bytes of the big-endian `u32` length prefix in front of every control-lane frame.
pub const LEN_PREFIX: usize = 4;

/// Key codes are `page_selector | usage`: the low 16 bits hold a USB HID usage id and the
/// high 16 bits select its usage page. Selector 0 is the keyboard page (0x07), so plain
/// keyboard usages need no tag.
pub const PAGE_KEYBOARD: u32 = 0;
/// HID consumer page (0x0C): media, volume, brightness, eject.
pub const PAGE_CONSUMER: u32 = 0x0C << 16;
/// Apple vendor "top case" page (0xFF): Fn / Globe is usage 0x03.
pub const PAGE_APPLE_TOP_CASE: u32 = 0xFF << 16;

/// Stable device identity, derived from the device's public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PeerId(pub [u8; 16]);

impl PeerId {
    /// Lower-case hex of the id: a stable, collision-free name for files and screens.
    pub fn to_hex(&self) -> String {
        hex::hex(&self.0)
    }

    /// Inverse of [`PeerId::to_hex`]; `None` unless `s` is exactly 32 hex digits.
    pub fn from_hex(s: &str) -> Option<Self> {
        hex::unhex(s).map(Self)
    }
}

/// Operating system a peer runs. Receivers use it to remap modifier keys between the
/// Apple and PC keyboard conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Os {
    /// Apple macOS; Command is the primary shortcut modifier.
    MacOs,
    /// Microsoft Windows; Control is the primary shortcut modifier.
    Windows,
    /// Linux desktop; Control is the primary shortcut modifier.
    Linux,
    /// Android; follows the PC convention with Control as the shortcut modifier.
    Android,
}

impl Os {
    /// The lower-case name logs, bug reports and discovery use: `macos`, `windows`, `linux`, `android`.
    pub const fn id(self) -> &'static str {
        match self {
            Os::MacOs => "macos",
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::Android => "android",
        }
    }

    /// Inverse of [`Os::id`]; `None` for anything else.
    pub fn from_id(id: &str) -> Option<Self> {
        [Os::MacOs, Os::Windows, Os::Linux, Os::Android]
            .into_iter()
            .find(|os| os.id() == id)
    }
}

/// Pointer button, independent of how the local OS numbers its buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Button {
    /// Primary button.
    Left,
    /// Secondary button, usually opening a context menu.
    Right,
    /// Middle button or pressed scroll wheel.
    Middle,
    /// Side button that navigates back (mouse button 4).
    Back,
    /// Side button that navigates forward (mouse button 5).
    Forward,
}

/// Units of a scroll delta. Apple Magic Mouse / trackpads report pixels; notched wheels lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollUnit {
    /// Logical pixels, as reported by high-resolution devices such as trackpads.
    Pixel,
    /// 1/120 of a notch, matching Windows `WHEEL_DELTA` granularity.
    Notch120,
}

/// Logical pixels one wheel notch scrolls when a notched delta is replayed as pixels.
pub const PX_PER_NOTCH: i32 = 240;
const _: () = assert!(
    PX_PER_NOTCH % 120 == 0,
    "ScrollUnit::pixels needs whole pixels per 1/120 notch"
);

impl ScrollUnit {
    /// `v` of this unit in pixels: pixels as they are, a [`ScrollUnit::Notch120`] delta at
    /// [`PX_PER_NOTCH`] pixels a notch (saturating).
    pub const fn pixels(self, v: i32) -> i32 {
        match self {
            Self::Pixel => v,
            // Exact while PX_PER_NOTCH is a whole multiple of 120, and it saturates at the end.
            Self::Notch120 => v.saturating_mul(PX_PER_NOTCH / 120),
        }
    }
}

/// `base` doubled `step` times, at most `max`: the wait before a retry, for back-offs that grow.
pub fn doubled(base: std::time::Duration, step: u32, max: std::time::Duration) -> std::time::Duration {
    base.saturating_mul(1u32.checked_shl(step).unwrap_or(u32::MAX)).min(max)
}

/// How long a session must have lived for its peer to count as reachable again: one that is lost sooner is
/// a failure, so a peer that connects and drops at once is not redialed at handshake speed.
pub const STABLE_LINK: std::time::Duration = std::time::Duration::from_secs(30);

/// Phase of a continuous scroll or gesture; lets the receiving Mac reproduce
/// rubber-banding and momentum (inertial) scrolling. Gestures never use `Momentum*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Discrete event outside any phase, such as one notch of a mouse wheel.
    None,
    /// First event of a continuous scroll or gesture: the fingers started moving.
    Began,
    /// Update within a scroll or gesture that has already begun.
    Changed,
    /// The fingers lifted and the scroll or gesture finished normally.
    Ended,
    /// The scroll or gesture was aborted, for example by the system.
    Cancelled,
    /// Fingers touched the trackpad but have not moved yet; stops running momentum.
    MayBegin,
    /// First synthetic inertial event after the fingers lifted.
    MomentumBegan,
    /// Inertial update while momentum scrolling decays.
    Momentum,
    /// Momentum scrolling came to rest or was interrupted.
    MomentumEnded,
}

/// Trackpad gestures, delivered natively on macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Gesture {
    /// Pinch; scale delta in thousandths (`1000` = +100%).
    Magnify {
        /// Scale change in thousandths; negative values zoom out.
        milli: i32,
    },
    /// Rotation delta in thousandths of a degree.
    Rotate {
        /// Rotation change since the previous event, in thousandths of a degree.
        millideg: i32,
    },
    /// Smart zoom: a double tap (one finger on a Magic Mouse, two on a trackpad).
    SmartZoom,
    /// Two fingers double-tapped a Magic Mouse (macOS: Mission Control). Sent once, with
    /// [`Phase::None`]; the receiver decides what it does. Only to a peer with [`FEATURE_GESTURES`].
    TwoFingerDoubleTap,
    /// Two (or three, or four) fingers swiped sideways and the swipe committed (macOS: switch
    /// Space). Sent once, with [`Phase::None`]; the receiver decides what it does. Only to a
    /// peer with [`FEATURE_GESTURES`].
    TwoFingerSwipe {
        /// `true` if the fingers moved to the right.
        right: bool,
    },
}

/// Reliable, ordered control-lane message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Control {
    /// First message on a new connection: introduces the sending peer.
    Hello {
        /// Sender's [`PROTOCOL_VERSION`].
        version: u16,
        /// Sender's identity; must match the identity authenticated by TLS.
        peer: PeerId,
        /// Human-readable device name shown in the UI.
        name: String,
        /// Sender's operating system, used for modifier-key remapping.
        os: Os,
        /// Width of the sender's screen in pixels (see [`Rect`]).
        width: u32,
        /// Height of the sender's screen in pixels.
        height: u32,
        /// Optional capabilities the sender supports, as `FEATURE_*` bits. Unknown bits are
        /// ignored, so a newer peer can announce more than an older one understands.
        features: u64,
    },
    /// Cursor focus moves to `peer`, at that peer's local pixel coordinates. Motion
    /// datagrams of this focus period start at `seq`; older ones are stale.
    Focus {
        /// Peer that now holds the cursor.
        peer: PeerId,
        /// Horizontal entry point, local to `peer`'s screen.
        x: i32,
        /// Vertical entry point, local to `peer`'s screen.
        y: i32,
        /// First motion-lane sequence number that belongs to this focus period.
        seq: u32,
    },
    /// Carries the pointer position: the control lane is not ordered against motion
    /// datagrams, so a click must not depend on the last datagram having arrived.
    Button {
        /// Button that changed state.
        button: Button,
        /// `true` for press, `false` for release.
        pressed: bool,
        /// Pointer x at the time of the click, local to the focused screen.
        x: i32,
        /// Pointer y at the time of the click, local to the focused screen.
        y: i32,
    },
    /// Scroll wheel or trackpad scroll on the focused peer.
    Scroll {
        /// Horizontal delta in `unit`s, with the sign convention of the source device.
        dx: i32,
        /// Vertical delta in `unit`s, with the sign convention of the source device.
        dy: i32,
        /// Unit of `dx` and `dy`.
        unit: ScrollUnit,
        /// Position of this event within a continuous scroll.
        phase: Phase,
    },
    /// Trackpad gesture, reproduced natively when the focused peer is a Mac.
    Gesture {
        /// The gesture and its delta.
        gesture: Gesture,
        /// Position of this event within the gesture; never a `Momentum*` phase.
        phase: Phase,
    },
    /// `code` is `page_selector | HID usage`; see [`PAGE_KEYBOARD`].
    Key {
        /// Usage page selector ORed with the HID usage id, as typed on the source keyboard.
        code: u32,
        /// `true` for key-down, `false` for key-up.
        pressed: bool,
    },
    /// Replicated Desk layout (ARCHITECTURE §3).
    Desk(Desk),
    /// Copied text, sent inline on the control lane (ARCHITECTURE §6); images and files use
    /// [`Control::ClipOffer`].
    Clipboard {
        /// Clipboard contents as UTF-8 text; bounded by [`MAX_FRAME_LEN`].
        text: String,
    },
    /// The sender copied non-text content and offers it. Nothing is sent until the
    /// receiver answers with [`Control::ClipGet`]. Free builds ignore it; sharing is a
    /// Pro feature (ARCHITECTURE §6).
    ClipOffer {
        /// Random id naming this offer; the transfer stream carries the same id.
        id: [u8; 16],
        /// What the offer holds.
        kind: ClipKind,
        /// The items on offer: one image, or the copied files.
        #[serde(
            deserialize_with = "capped::<_, _, MAX_CLIP_ITEMS>",
            serialize_with = "cap_list::<_, _, MAX_CLIP_ITEMS>"
        )]
        items: Vec<ClipItem>,
    },
    /// The receiver wants the content of offer `id`; the sender then opens a transfer stream.
    ClipGet {
        /// Id of the [`Control::ClipOffer`] being requested.
        id: [u8; 16],
    },
    /// Withdraws offer `id`, or abandons its transfer; either side may send it.
    ClipCancel {
        /// Id of the offer or transfer being dropped.
        id: [u8; 16],
    },
    /// Text the sender's own keyboard layout produced for a key press, for a receiver with
    /// no keyboard of its own (an Android TV), so any layout types correctly there.
    ///
    /// Routing rule: to such a receiver, a key-down that yields text is sent as `KeyText`
    /// *instead of* `Key` (never both, or the text would be typed twice); every other key
    /// (arrows, Enter, Backspace, Tab, Escape, modifiers, Ctrl/Cmd shortcuts, key-ups) is a
    /// plain [`Control::Key`]. A dead key sends nothing until it composes. Only a Pro hub
    /// sends it, and only to an Android peer; receivers drop a message that fails
    /// [`key_text_is_valid`].
    KeyText {
        /// The key's code as in [`Control::Key`], for logging and fallbacks.
        code: u32,
        /// The text to type: 1 to [`MAX_KEY_TEXT_CHARS`] characters, none a control character.
        text: String,
    },
    /// An opaque statement for the official app (1 to [`MAX_LEASE_LEN`] bytes; this
    /// crate never looks inside). Only sent to a peer that announced [`FEATURE_LEASE`]; the
    /// open controller ignores it.
    Lease(
        #[serde(
            deserialize_with = "bounded_bytes::<MAX_LEASE_LEN, _>",
            serialize_with = "check_bytes::<MAX_LEASE_LEN, _>"
        )]
        Vec<u8>,
    ),
    /// The sender's monitors in pixels, in its own box coordinates (the box's top-left is the
    /// origin). Every peer sends it right after [`Control::Hello`], and again whenever its
    /// monitors change while connected: the box is the one around the list, so the new size
    /// travels with it. The receiver then authors a new [`Control::Desk`] around the new monitors
    /// and the link stays up.
    Monitors {
        /// One rectangle per monitor, at most [`MAX_MONITORS`].
        #[serde(
            deserialize_with = "capped::<_, _, MAX_MONITORS>",
            serialize_with = "cap_list::<_, _, MAX_MONITORS>"
        )]
        list: Vec<Rect>,
    },
    /// An opaque message for the official app (1 to [`MAX_PHONE_LEN`] bytes; this crate never
    /// looks inside). Only sent to a peer that announced [`FEATURE_PHONE`]; the open controller
    /// ignores it.
    Phone(
        #[serde(
            deserialize_with = "bounded_bytes::<MAX_PHONE_LEN, _>",
            serialize_with = "check_bytes::<MAX_PHONE_LEN, _>"
        )]
        Vec<u8>,
    ),
}

/// Serde hook for an opaque byte field ([`Control::Lease`], [`Control::Phone`]): refuses to
/// write one that is empty or over `MAX` bytes.
fn check_bytes<const MAX: usize, S: serde::Serializer>(b: &Vec<u8>, s: S) -> Result<S::Ok, S::Error> {
    if !(1..=MAX).contains(&b.len()) {
        return Err(serde::ser::Error::custom("size out of range"));
    }
    b.serialize(s)
}

/// Serde hook: reads an opaque byte field and refuses one that is empty or over `MAX` bytes.
fn bounded_bytes<'de, const MAX: usize, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    // `capped` stops at byte MAX + 1, so a small frame cannot claim a big allocation first.
    let b = capped::<_, u8, MAX>(d)?;
    if b.is_empty() {
        return Err(serde::de::Error::custom("size out of range"));
    }
    Ok(b)
}

/// Most items one [`Control::ClipOffer`] may list: a bound on decoding, well above the hub's own
/// 100-file rule, so an offer past that rule is refused politely rather than ending the link.
pub const MAX_CLIP_ITEMS: usize = 1024;

/// Most screens one [`Desk`] may hold: checked on decoding, so a sender must keep to it (the hub does).
pub const MAX_DESK_SCREENS: usize = 64;

/// Most monitors one [`Control::Monitors`] may list: checked on decoding, so a sender must keep to it.
pub const MAX_MONITORS: usize = 16;

/// Longest [`DeskScreen::name`] in bytes; names are 32-character hex ids in practice.
pub const MAX_SCREEN_NAME_LEN: usize = 64;

/// Serde hook: reads a screen name and refuses one over [`MAX_SCREEN_NAME_LEN`].
fn screen_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let s = String::deserialize(d)?;
    if s.len() > MAX_SCREEN_NAME_LEN {
        return Err(serde::de::Error::custom("screen name too long"));
    }
    Ok(s)
}

/// Serde hook: refuses to write a screen name over [`MAX_SCREEN_NAME_LEN`], as decoding refuses it.
fn check_screen_name<S: serde::Serializer>(n: &String, s: S) -> Result<S::Ok, S::Error> {
    if n.len() > MAX_SCREEN_NAME_LEN {
        return Err(serde::ser::Error::custom("screen name too long"));
    }
    n.serialize(s)
}

/// Serde hook: refuses to write a list over `MAX` items, as decoding refuses it, so a sender
/// that breaks the cap gets an error here and not a dropped link.
fn cap_list<T: Serialize, S: serde::Serializer, const MAX: usize>(v: &Vec<T>, s: S) -> Result<S::Ok, S::Error> {
    if v.len() > MAX {
        return Err(serde::ser::Error::custom("list too long"));
    }
    v.serialize(s)
}

/// Serde hook: reads a list, stopping with an error at item `MAX + 1`, so a small frame cannot
/// expand into a large allocation (the items are never all built before the count is known).
fn capped<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>, const MAX: usize>(d: D) -> Result<Vec<T>, D::Error> {
    /// Collects at most `MAX` items.
    struct Capped<T, const MAX: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MAX: usize> serde::de::Visitor<'de> for Capped<T, MAX> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "a list of at most {MAX} items")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX));
            while let Some(item) = seq.next_element()? {
                if out.len() == MAX {
                    return Err(serde::de::Error::custom("list too long"));
                }
                out.push(item);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(Capped::<T, MAX>(std::marker::PhantomData))
}

/// Most characters one [`Control::KeyText`] may carry (a base letter plus combining marks).
pub const MAX_KEY_TEXT_CHARS: usize = 8;

/// Most characters one call of the platform injector types; it types nothing of a longer text.
/// Callers that split text into pieces (the phone remote) size them to this, so no piece is lost.
pub const MAX_TYPED_CHARS: usize = 64;

/// This executable's path, like [`std::env::current_exe`], except that a trailing ` (deleted)` is dropped when
/// the path without it exists. Linux reports that suffix after a package upgrade replaced the running binary
/// on disk; the new file sits at the plain path, which a restart or a login item must use.
pub fn current_exe() -> std::io::Result<std::path::PathBuf> {
    std::env::current_exe().map(without_deleted)
}

/// The AppImage file this program runs from, or `None`. The AppImage runtime sets `APPIMAGE` (the file)
/// and `APPDIR` (its temporary mount) for its program, and every child process inherits both, so they
/// count only while `exe` lies inside that mount: a .deb install started from a terminal that is itself an
/// AppImage must not register or restart the terminal. The file, with links resolved, must be called
/// `Overdesk*.AppImage`.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
#[must_use]
pub fn running_appimage(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    appimage_in(exe, |k| std::env::var_os(k))
}

/// [`running_appimage`] given how to read an environment variable.
fn appimage_in(exe: &std::path::Path, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    appimage_of(exe, var("APPIMAGE")?.as_ref(), var("APPDIR")?.as_ref())
}

/// [`running_appimage`] given the two variables' values.
fn appimage_of(
    exe: &std::path::Path,
    appimage: &std::path::Path,
    appdir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    // has_root keeps an empty or relative APPDIR from matching every path; the mount sits under TMPDIR,
    // which may be a link, while the executable's own path is already resolved.
    if !appdir.has_root()
        || !(exe.starts_with(appdir) || std::fs::canonicalize(appdir).is_ok_and(|d| exe.starts_with(d)))
    {
        return None;
    }
    let real = std::fs::canonicalize(appimage).ok()?;
    let name = real.file_name()?.to_str()?;
    (name.starts_with("Overdesk") && name.ends_with(".AppImage")).then_some(real)
}

/// `path` without a trailing ` (deleted)` when what is left exists, else `path` unchanged.
fn without_deleted(path: std::path::PathBuf) -> std::path::PathBuf {
    match path.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(live) if std::path::Path::new(live).exists() => live.into(),
        _ => path,
    }
}

/// Whether `text` is acceptable in a [`Control::KeyText`]: non-empty, at most
/// [`MAX_KEY_TEXT_CHARS`] characters, and none that is a control character or hidden (the
/// invisible and text-reordering characters listed on `is_hidden`). Joiners (ZWJ, ZWNJ)
/// and variation selectors stay: emoji and many scripts need them. Receivers check this
/// because the text goes straight into a focused field.
pub fn key_text_is_valid(text: &str) -> bool {
    let mut n = 0;
    for c in text.chars() {
        n += 1;
        let bad = c.is_control() || is_hidden(c);
        if n > MAX_KEY_TEXT_CHARS || bad {
            return false;
        }
    }
    n > 0
}

/// The one list of characters that hide or reorder text, shared by [`key_text_is_valid`]
/// and [`is_invisible`] so the two cannot drift: the soft hyphen, direction marks (U+200E,
/// U+200F, U+061C), the zero-width space, line and paragraph separators and bidi
/// embeddings/overrides (U+2028-202E), word joiner, invisible operators and bidi isolates
/// (U+2060-206F), the BOM, the unassigned specials and interlinear annotation controls
/// (U+FFF0-FFFB), shorthand format controls (U+1BCA0-1BCA3), musical format controls
/// (U+1D173-1D17A), Egyptian hieroglyph format controls (U+13430-1343F), tag characters and
/// the reserved default-ignorables around the variation selectors supplement (U+E0000-E00FF,
/// U+E01F0-E0FFF), noncharacters, the Mongolian vowel separator and the default-ignorable
/// fillers (U+034F, U+115F, U+1160, U+17B4, U+17B5, U+3164, U+FFA0). It excludes the
/// joiners ZWJ and ZWNJ, which emoji and many scripts need.
fn is_hidden(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F
            | 0x1160
            | 0x17B4
            | 0x17B5
            | 0x180E
            | 0x200B
            | 0x200E
            | 0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFDD0..=0xFDEF
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFFB
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE00FF
            | 0xE01F0..=0xE0FFF
    ) || u & 0xFFFE == 0xFFFE
}

/// Characters that change how a name displays without being visible: everything hidden
/// for [`key_text_is_valid`] plus the joiners ZWJ and ZWNJ (U+200C, U+200D). Key text
/// keeps the joiners; names (devices, files) drop or reject them. Variation selectors are
/// allowed in both.
fn is_invisible(c: char) -> bool {
    is_hidden(c) || matches!(c, '\u{200C}' | '\u{200D}')
}

/// A control or invisible character: what text from the network must not show or smuggle in
/// (a forged log line, a hidden direction change).
pub fn is_unsafe_char(c: char) -> bool {
    c.is_control() || is_invisible(c)
}

/// Longest [`ClipItem::name`] [`clip_name_is_valid`] accepts, in bytes (a common file
/// system limit).
const MAX_CLIP_NAME_BYTES: usize = 255;

/// Whether `name` is safe to use as a [`ClipItem::name`] when saving received content on
/// any OS: non-empty, at most 255 bytes, exactly one normal path
/// component, no separator (`/`, `\`), no `..`, none of the Windows-reserved characters
/// `: < > " | ? *`, no control or invisible character (which rejects
/// the joiners too), not ending in `.` or a space, and not a reserved device name (CON,
/// PRN, AUX, NUL, CONIN$, CONOUT$, CLOCK$, COM0-9, LPT0-9 including the superscript digits,
/// any case, with or without an extension).
///
/// The wire format does not enforce this: it is the receiver's duty to check every item
/// before touching the file system, and to drop an offer that fails.
pub fn clip_name_is_valid(name: &str) -> bool {
    use std::path::{Component, Path};
    // Compared by chars: Windows also treats the superscript digits (1, 2, 3) after COM/LPT as
    // devices, and ignores trailing white space in the stem.
    let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let mut chars = stem.chars();
    let port = matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some('C'), Some('O'), Some('M')) | (Some('L'), Some('P'), Some('T'))
    ) && matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None));
    let device = port
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
        );
    let mut parts = Path::new(name).components();
    let one_normal = matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None));
    one_normal
        && !device
        && name.len() <= MAX_CLIP_NAME_BYTES
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(is_unsafe_char)
}

/// What a [`Control::ClipOffer`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    /// One image.
    Image,
    /// One or more files.
    Files,
}

/// One item of a [`Control::ClipOffer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipItem {
    /// File name without any directory part, or a label for an image. Untrusted: the
    /// receiver must check it with [`clip_name_is_valid`] before using it as a path.
    pub name: String,
    /// Size in bytes of the item's content.
    pub size: u64,
}

/// One screen in the shared pixel plane (see [`Rect`]), owned by `peer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeskScreen {
    /// Device that owns and displays this screen.
    pub peer: PeerId,
    /// Screen name, at most [`MAX_SCREEN_NAME_LEN`] bytes. Pro's hub requires the canonical,
    /// unique name; the open daemon does not look at it.
    #[serde(deserialize_with = "screen_name", serialize_with = "check_screen_name")]
    pub name: String,
    /// Left edge in global Desk pixels.
    pub x: i32,
    /// Top edge in global Desk pixels.
    pub y: i32,
    /// Width in pixels; must be non-zero.
    pub w: u32,
    /// Height in pixels; must be non-zero.
    pub h: u32,
}

impl From<&DeskScreen> for Rect {
    fn from(s: &DeskScreen) -> Self {
        Self {
            x: s.x,
            y: s.y,
            w: s.w,
            h: s.h,
        }
    }
}

/// The replicated Desk document. Carries layout only, never trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Desk {
    /// Edit counter; together with `author` it orders competing documents.
    pub version: u64,
    /// Peer that made this edit; breaks ties between equal versions.
    pub author: PeerId,
    /// Every screen on the Desk; rectangles must not overlap.
    #[serde(
        deserialize_with = "capped::<_, _, MAX_DESK_SCREENS>",
        serialize_with = "cap_list::<_, _, MAX_DESK_SCREENS>"
    )]
    pub screens: Vec<DeskScreen>,
}

impl Desk {
    /// Whether this document replaces `current`: the higher `(version, author)` wins, so two
    /// edits made at the same version resolve the same way on both computers.
    pub fn outranks(&self, current: &Desk) -> bool {
        (self.version, self.author) > (current.version, current.author)
    }
}

/// Pre-trust handshake (ARCHITECTURE §7). Its own type, and the only one decoded before trust, so
/// whatever an unpaired peer sends is at most a pairing message, never a `Control`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pairing {
    /// Dialer commits to its nonce before seeing the listener's.
    Commit {
        /// `SHA-256("overdesk-pair-commit-v1" || dialer fingerprint || dialer nonce)`.
        digest: [u8; 32],
    },
    /// Listener's reply to [`Pairing::Commit`]: its own fresh nonce.
    Nonce {
        /// Random nonce chosen by the listener for this pairing attempt.
        nonce: [u8; 32],
    },
    /// Dialer opens its commitment; the listener checks it against the earlier digest.
    Reveal {
        /// The dialer's nonce that was hashed into [`Pairing::Commit`].
        nonce: [u8; 32],
    },
    /// The user confirmed that both screens show the same code.
    Confirm,
    /// The user declined, or the codes differed; the pairing attempt ends untrusted.
    Reject,
}

/// Motion-lane datagram: absolute pointer position on the focused screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Motion {
    /// Wrap-around sequence number; receivers drop anything not newer than the last.
    pub seq: u32,
    /// Pointer x in pixels local to the focused screen.
    pub x: i32,
    /// Pointer y in pixels local to the focused screen.
    pub y: i32,
}

/// Why a stream frame (control or pairing) could not be encoded or decoded.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    /// Payload length in bytes exceeds [`MAX_FRAME_LEN`].
    #[error("frame length {0} exceeds limit {MAX_FRAME_LEN}")]
    TooLarge(usize),
    /// postcard refused the message on encode or decode (a cap hook, a bad value or an unknown
    /// variant), or trailing bytes follow it. postcard drops serde's custom texts, so a broken
    /// cap shows only as a generic serde error.
    #[error("malformed message: {0}")]
    Malformed(String),
}

/// Maps a postcard error to [`FrameError::Malformed`], keeping postcard's own description
/// (for a cap hook that is only the generic serde error, as postcard drops custom texts).
fn malformed(e: postcard::Error) -> FrameError {
    FrameError::Malformed(e.to_string())
}

/// Encode one stream message as `u32 big-endian length || postcard payload`.
/// Fails with `TooLarge` rather than emit a frame the peer would reject.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    // The payload is written straight after a placeholder prefix: one buffer, no copy. Sized up
    // front (a counting pass that copies nothing), so a 1 MiB clipboard is not grown by doubling.
    let size = postcard::experimental::serialized_size(msg).map_err(malformed)?;
    if size > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(size));
    }
    let mut prefix = Vec::with_capacity(LEN_PREFIX + size);
    prefix.extend_from_slice(&[0; LEN_PREFIX]);
    let mut frame = postcard::to_extend(msg, prefix).map_err(malformed)?;
    // The cast cannot truncate: `size` was bounded by MAX_FRAME_LEN, and is the payload's length.
    frame[..LEN_PREFIX].copy_from_slice(&(size as u32).to_be_bytes());
    Ok(frame)
}

/// Decodes one message from a frame's payload (its length prefix already read and checked
/// against [`MAX_FRAME_LEN`]); trailing bytes are [`FrameError::Malformed`].
pub fn decode_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, FrameError> {
    let (msg, rest) = postcard::take_from_bytes(payload).map_err(malformed)?;
    if rest.is_empty() {
        Ok(msg)
    } else {
        Err(FrameError::Malformed(format!("{} trailing bytes", rest.len())))
    }
}

/// The longest encoded [`Motion`]: a `u32` and two `i32`s, each at most a 5-byte varint.
const MAX_MOTION_LEN: usize = 15;

/// Encode a motion datagram (no length prefix: the datagram is the frame).
pub fn encode_motion(m: &Motion) -> Vec<u8> {
    // Encoded on the stack, then copied once at its exact size: the `Vec` becomes quinn's
    // `Bytes` without a shrinking reallocation, so the whole cost is one allocation.
    let mut buf = [0; MAX_MOTION_LEN];
    postcard::to_slice(m, &mut buf)
        .expect("three varints fit MAX_MOTION_LEN")
        .to_vec()
}

/// Decode one motion datagram. The datagram must hold exactly one [`Motion`]: missing or
/// trailing bytes give `None`, with no error text built, since a bad datagram is just dropped.
pub fn decode_motion(datagram: &[u8]) -> Option<Motion> {
    let (m, rest) = postcard::take_from_bytes(datagram).ok()?;
    rest.is_empty().then_some(m)
}

/// Accepts only motion newer than the last accepted one, using wrap-safe
/// serial-number arithmetic so `seq` may overflow freely. Create one per connection:
/// a restarted sender reconnects, so it never meets a stale gate.
#[derive(Debug, Default)]
pub struct SeqGate {
    /// Highest sequence number accepted so far; `None` until the first one, which is
    /// then accepted unconditionally.
    last: Option<u32>,
}

impl SeqGate {
    /// Starts a new focus period: only `seq` and later are accepted from now on.
    pub fn start_at(&mut self, seq: u32) {
        self.last = Some(seq.wrapping_sub(1));
    }

    /// Records `seq` and returns `true` if it is newer than every sequence number accepted
    /// so far; returns `false` for duplicates and stale or reordered datagrams.
    pub fn accept(&mut self, seq: u32) -> bool {
        // RFC 1982 style: the wrapped difference read as signed is positive iff `seq` is
        // ahead of `last` by less than half the u32 space.
        let newer = self.last.is_none_or(|last| (seq.wrapping_sub(last) as i32) > 0);
        if newer {
            self.last = Some(seq);
        }
        newer
    }
}

#[cfg(test)]
mod tests;
