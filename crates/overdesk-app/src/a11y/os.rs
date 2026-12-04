// SPDX-License-Identifier: AGPL-3.0-only
//! VoiceOver: attaches AccessKit's macOS adapter to the NSView iced's window already has, and carries
//! the reader's actions back to the app. The tree itself is built, and the actions are decoded, in the
//! parent module, which is tested; this file only talks to the system (the adapter lives on the main
//! thread, where iced runs a window callback), so no test can run it.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
use accesskit_macos::{QueuedEvents, SubclassingAdapter};
use iced::futures::SinkExt;
use iced::window::raw_window_handle::RawWindowHandle;
use overdesk_net::sync::Relock;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use super::{ACTIVE, Ask, FOCUSED, Item, ask_of, tree};

/// The pump from the reader to the app: the adapter sends, the app's subscription takes the receiver once.
type Pump = (Sender<Ask>, Mutex<Option<Receiver<Ask>>>);

/// The pump, made on first use.
static ASKS: OnceLock<Pump> = OnceLock::new();

/// The pump's two ends.
fn asks() -> &'static Pump {
    ASKS.get_or_init(|| {
        let (tx, rx) = channel(16);
        (tx, Mutex::new(Some(rx)))
    })
}

/// What the reader asked, as the app's messages, for as long as the app runs. Wakes the app only
/// when the reader does something: no polling.
pub fn events() -> impl iced::futures::Stream<Item = Ask> {
    iced::stream::channel(8, async |mut out: iced::futures::channel::mpsc::Sender<Ask>| {
        let Some(mut rx) = asks().1.relock().take() else {
            return;
        };
        while let Some(ask) = rx.recv().await {
            if out.send(ask).await.is_err() {
                return;
            }
        }
    })
}

/// Wakes the reader's side: the first time a reader asks for the tree, the app sends it.
struct Activation;

impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        ACTIVE.store(true, Ordering::Relaxed);
        let _ = asks().0.try_send(Ask::Refresh); // full: the reader is already being served
        None // sent a moment later, once the screen has been walked
    }
}

/// Hands the reader's actions to the app.
struct Actions;

impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        if let Some(ask) = ask_of(&request) {
            let _ = asks().0.try_send(ask); // full: a reader's action dropped is harmless, it asks again
        }
    }
}

/// What the adapter was last given, so an unchanged screen sends nothing.
type Sent = (Vec<Item>, f32, bool);

thread_local! {
    /// The adapter, on the main thread it must stay on.
    static ADAPTER: RefCell<Option<SubclassingAdapter>> = const { RefCell::new(None) };
    /// What it was last given.
    static SENT: RefCell<Option<Sent>> = const { RefCell::new(None) };
}

/// Attaches the adapter to the window's view. A failure to attach leaves the app without a screen reader, not without a window.
pub(super) fn attach(window: &dyn iced::window::Window) -> bool {
    let Ok(handle) = window.window_handle() else {
        overdesk_proto::log::warn("the screen reader could not be attached: the window has no handle yet");
        return false;
    };
    let RawWindowHandle::AppKit(view) = handle.as_raw() else {
        overdesk_proto::log::warn("the screen reader could not be attached: the window is not an AppKit view");
        return false;
    };
    // The adapter panics if the view is already observed or already has one; the app must outlive that.
    let adapter = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `view` is the live NSView of the window iced owns: this runs inside iced's window
        // callback, on the main thread, while the window exists; the adapter retains the view itself.
        #[allow(unsafe_code)]
        unsafe {
            SubclassingAdapter::new(view.ns_view.as_ptr(), Activation, Actions)
        }
    }));
    match adapter {
        Ok(adapter) => {
            ADAPTER.with_borrow_mut(|a| *a = Some(adapter));
            SENT.with_borrow_mut(|s| *s = None); // the new adapter has been given nothing yet
            true
        }
        Err(_) => {
            overdesk_proto::log::warn("the screen reader could not be attached to the window");
            false
        }
    }
}

/// Lets go of the adapter, which holds the closed window's view (and with it the view's frame buffers) for as long as it lives.
pub(super) fn detach(_: &dyn iced::window::Window) {
    ADAPTER.with_borrow_mut(|a| *a = None);
    SENT.with_borrow_mut(|s| *s = None);
}

/// Gives the adapter the screen as it is now, if it changed (see [`Sent`]), and tells VoiceOver.
/// Only called once a reader has asked for the tree, so the adapter takes the first one in full.
pub(super) fn publish(_: &dyn iced::window::Window, items: Vec<Item>, scale: f32) {
    let focused = FOCUSED.load(Ordering::Relaxed);
    let same = SENT.with_borrow(|s| {
        s.as_ref()
            .is_some_and(|s| s.0 == items && s.1 == scale && s.2 == focused)
    });
    if same {
        return;
    }
    // The events are raised after the borrow ends: VoiceOver may ask the adapter back while they are.
    let events = ADAPTER.with_borrow_mut(|a| {
        let adapter = a.as_mut()?;
        let moved = adapter.update_view_focus_state(focused);
        let updated = adapter.update_if_active(|| tree(&items, scale));
        Some((moved, updated))
    });
    if let Some((moved, updated)) = events {
        SENT.with_borrow_mut(|s| *s = Some((items, scale, focused)));
        moved.into_iter().chain(updated).for_each(QueuedEvents::raise);
    }
}
