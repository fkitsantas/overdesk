// SPDX-License-Identifier: AGPL-3.0-only
//! What this computer does when a Mac reports a gesture (a Magic Mouse double-tap or swipe).
//! The Mac only says what the fingers did; the user picks the action here, per gesture.

use std::path::Path;
use std::sync::{OnceLock, PoisonError, RwLock};

use overdesk_net::transport::NetError;
pub use overdesk_platform::input::{Desktop, GestureAction};
use overdesk_proto::{FEATURE_MAGIC_MOUSE, FEATURE_TRACKPAD, Gesture, Os};

/// The settings file in the store folder: `trigger=action` lines, `seen=<Mac name>` and `zoom=<steps>`.
const GESTURES_FILE: &str = "gestures.txt";

/// The most steps the window is enlarged: four quarters, twice the size.
pub const ZOOM_MAX: u8 = 4;

/// What the fingers did, as the settings list them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Two fingers double-tapped a Magic Mouse (macOS: Mission Control).
    DoubleTap,
    /// A sideways swipe with the fingers moving left (macOS: the Space to the right).
    SwipeLeft,
    /// A sideways swipe with the fingers moving right (macOS: the Space to the left).
    SwipeRight,
    /// Smart zoom (macOS: a double tap).
    SmartZoom,
}

impl Trigger {
    /// Every trigger, in the order the window lists them.
    pub const ALL: [Self; 4] = [Self::DoubleTap, Self::SwipeLeft, Self::SwipeRight, Self::SmartZoom];

    /// The word saved in the file.
    pub const fn id(self) -> &'static str {
        match self {
            Self::DoubleTap => "double-tap",
            Self::SwipeLeft => "swipe-left",
            Self::SwipeRight => "swipe-right",
            Self::SmartZoom => "smart-zoom",
        }
    }

    /// What the window calls it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::DoubleTap => "Two-finger double-tap",
            Self::SwipeLeft => "Swipe left",
            Self::SwipeRight => "Swipe right",
            Self::SmartZoom => "Smart zoom",
        }
    }

    /// Which trigger `gesture` is; `None` for a pinch or rotation, which Windows replays natively.
    pub const fn of(gesture: Gesture) -> Option<Self> {
        match gesture {
            Gesture::TwoFingerDoubleTap => Some(Self::DoubleTap),
            Gesture::TwoFingerSwipe { right: false } => Some(Self::SwipeLeft),
            Gesture::TwoFingerSwipe { right: true } => Some(Self::SwipeRight),
            Gesture::SmartZoom => Some(Self::SmartZoom),
            Gesture::Magnify { .. } | Gesture::Rotate { .. } => None,
        }
    }

    /// What it does until the user chooses: as macOS Spaces go, fingers moving right reveal the
    /// Space on the left, so swipe right is the previous desktop.
    pub const fn default_action(self) -> GestureAction {
        match self {
            Self::DoubleTap => GestureAction::Overview,
            Self::SwipeLeft => GestureAction::NextDesktop,
            Self::SwipeRight => GestureAction::PreviousDesktop,
            Self::SmartZoom => GestureAction::Nothing,
        }
    }
}

/// The action chosen for each [`Trigger`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestureMap(pub [GestureAction; 4]);

impl Default for GestureMap {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl GestureMap {
    /// Every [`Trigger`]'s [`default_action`](Trigger::default_action), in the order of the enum (a `const`
    /// cannot map over [`Trigger::ALL`]; a test pins the two together).
    const DEFAULT: Self = Self([
        GestureAction::Overview,
        GestureAction::NextDesktop,
        GestureAction::PreviousDesktop,
        GestureAction::Nothing,
    ]);

    /// The action for `trigger` on `desktop`: the choice if this desktop has it (a file may come
    /// from another computer), else the default, else nothing.
    pub fn get(&self, trigger: Trigger, desktop: Desktop) -> GestureAction {
        let has = |a: GestureAction| a.chord(desktop).is_some();
        [self.0[trigger as usize], trigger.default_action()]
            .into_iter()
            .find(|a| has(*a))
            .unwrap_or(GestureAction::Nothing)
    }

    /// Chooses `action` for `trigger`.
    pub fn set(&mut self, trigger: Trigger, action: GestureAction) {
        self.0[trigger as usize] = action;
    }
}

/// What is saved: the choices, the Mac that made the section appear, and how far the window is enlarged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// The action per gesture.
    pub map: GestureMap,
    /// The name of a Mac with a Magic Mouse or trackpad that was connected before, so the
    /// section stays after it leaves.
    pub seen: Option<String>,
    /// How many quarters larger than its normal size the window is drawn, up to [`ZOOM_MAX`].
    pub zoom: u8,
}

impl Settings {
    /// Reads settings text; a missing, unknown or malformed line leaves its default.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            if key == "seen" {
                let name = overdesk_net::text::sanitize_name(value).trim().to_owned();
                s.seen = (!name.is_empty()).then_some(name);
            } else if key == "zoom" {
                s.zoom = value.parse().unwrap_or(0).min(ZOOM_MAX);
            } else if let (Some(t), Some(a)) = (
                Trigger::ALL.into_iter().find(|t| t.id() == key),
                GestureAction::from_id(value),
            ) {
                s.map.set(t, a);
            }
        }
        s
    }

    /// The text of the file.
    pub fn render(&self) -> String {
        let mut text: String = Trigger::ALL
            .iter()
            .map(|t| format!("{}={}\n", t.id(), self.map.0[*t as usize].id()))
            .collect();
        if let Some(name) = &self.seen {
            text += &format!("seen={name}\n");
        }
        if self.zoom > 0 {
            text += &format!("zoom={}\n", self.zoom);
        }
        text
    }

    /// How many times its normal size the window is drawn.
    pub fn scale(&self) -> f32 {
        1.0 + f32::from(self.zoom) * 0.25
    }

    /// The saved settings; the defaults if there are none or the file is not UTF-8. A failed read is tried again
    /// a few times: on Windows a virus scanner can hold the file for a moment. Blocks meanwhile.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`], also logged, if the file is there but cannot be read, or is over 64 KiB (it holds a few
    /// short lines, so a bigger one is damaged). Use the defaults then, but do not save them over it unasked.
    pub fn load(dir: &Path) -> Result<Self, NetError> {
        let path = dir.join(GESTURES_FILE);
        let bytes = retrying(|| overdesk_net::store::read_capped(&path, 64 * 1024))
            .inspect_err(|e| overdesk_proto::log::warn(format_args!("could not read the gesture choices: {e}")))?;
        let text = bytes.and_then(|b| String::from_utf8(b).ok());
        Ok(Self::parse(&text.unwrap_or_default()))
    }

    /// Saves them, atomically. The caller makes them live with [`set_live`] first, so a slow disk never delays a choice.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if the file cannot be written; the choices still apply until the app quits.
    pub fn save(&self, dir: &Path) -> Result<(), NetError> {
        overdesk_net::store::write_private(&dir.join(GESTURES_FILE), self.render().as_bytes())
    }
}

/// What `read` gives, asked up to three times more, 50 ms apart, while it fails.
fn retrying<T>(mut read: impl FnMut() -> Result<T, NetError>) -> Result<T, NetError> {
    for _ in 0..3 {
        if let Ok(done) = read() {
            return Ok(done);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    read()
}

/// The choices the injector follows; read per gesture, so a change applies without reconnecting.
static LIVE: RwLock<GestureMap> = RwLock::new(GestureMap::DEFAULT);

/// Makes `map` the choices the injector follows.
pub fn set_live(map: GestureMap) {
    *LIVE.write().unwrap_or_else(PoisonError::into_inner) = map;
}

/// The kind of desktop this computer runs; read once.
pub fn desktop() -> Desktop {
    static HERE: OnceLock<Desktop> = OnceLock::new();
    *HERE.get_or_init(|| {
        desktop_of(
            crate::this_os(),
            &std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        )
    })
}

/// The kind of desktop a computer running `os` has, where `xdg` is its `XDG_CURRENT_DESKTOP`.
fn desktop_of(os: Os, xdg: &str) -> Desktop {
    match os {
        Os::Windows => Desktop::Windows,
        Os::MacOs => Desktop::Mac,
        _ => Desktop::from_desktop(xdg),
    }
}

/// Whether this computer lets the user choose the actions. A Mac does not: it types its own
/// system shortcuts for a Mac's gestures, as if the mouse were attached to it.
pub fn has_picker() -> bool {
    desktop() != Desktop::Mac
}

/// The keys to type for `gesture` under the live choices; `None` if it is not a mapped gesture
/// (a pinch, or smart zoom on a Mac, which are replayed as real gestures).
pub fn chord_for(gesture: Gesture) -> Option<&'static [u32]> {
    chord_on(gesture, desktop())
}

/// [`chord_for`] on `desktop`, so every desktop's rule can be tested on any computer.
fn chord_on(gesture: Gesture, desktop: Desktop) -> Option<&'static [u32]> {
    let trigger = Trigger::of(gesture)?;
    if desktop == Desktop::Mac && trigger == Trigger::SmartZoom {
        return None;
    }
    let map = *LIVE.read().unwrap_or_else(PoisonError::into_inner);
    Some(map.get(trigger, desktop).chord(desktop).unwrap_or_default())
}

/// Whether a peer with `os` and `features` is a Mac that reports a Magic Mouse or a trackpad.
pub fn reports_pointing(os: Os, features: u64) -> bool {
    os == Os::MacOs && features & (FEATURE_MAGIC_MOUSE | FEATURE_TRACKPAD) != 0
}

#[cfg(test)]
mod tests;
