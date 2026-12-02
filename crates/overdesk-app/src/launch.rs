// SPDX-License-Identifier: AGPL-3.0-only
//! Opening the window: the one place the app hands control to the windowing system. Everything
//! it calls is tested on its own; this file only wires the pieces and runs the event loop, which
//! no test can do.

use std::sync::{Arc, OnceLock, PoisonError};

use super::{
    App, EDITION, EXTENSION, Executor, Extension, HOST, Host, INTER, REQUESTS, SPAWN, Spawn, free_report, log_panics,
    sys, window_settings,
};
use crate::Edition;

/// Takes this user's single-instance lock, `false` when another copy of Overdesk holds it. Taken
/// once per process, so calling it again (as [`run_with`] does) returns the first answer. An
/// edition that does work before `run_with` (renewing a lease) calls it first and exits on `false`.
pub fn claim_single_instance() -> bool {
    static CLAIM: OnceLock<bool> = OnceLock::new();
    *CLAIM.get_or_init(sys::single_instance)
}

/// Opens the window as [`run`] does, with a licence row for `edition` and, when given, the
/// `extension`, if any. The controller is chosen at start-up, so a newly activated key
/// applies after a restart.
pub fn run_with(spawn: Spawn, edition: Edition, extension: Option<Arc<dyn Extension>>) -> iced::Result {
    let _ = EDITION.set(edition);
    if let Some(extension) = extension {
        let _ = EXTENSION.set(extension);
    }
    run(spawn)
}

/// Opens the window: Inter as the default font, the brand theme, and the controller's
/// state as a subscription. `spawn` starts the controller, so another build can bring its own.
pub fn run(spawn: Spawn) -> iced::Result {
    log_panics();
    let report = EDITION.get().map_or_else(|| free_report(0), |e| (e.report)(0));
    overdesk_proto::log::info(format_args!(
        "Overdesk {} ({}) on {}, {}",
        report.version,
        if report.pro { "Pro" } else { "Free" },
        overdeskd::os_version(),
        std::env::consts::ARCH
    ));
    // One copy per user: a second would install its own capture hook and tray icon before failing on the port.
    #[cfg(not(feature = "preview"))]
    if !claim_single_instance() {
        overdesk_proto::log::warn("another copy of Overdesk is already running; exiting");
        return Ok(());
    }
    let _ = SPAWN.set(spawn);
    if let Some(extension) = EXTENSION.get() {
        let (host, requests) = Host::channel();
        *REQUESTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(requests);
        let _ = HOST.set(host.clone());
        extension.startup(host); // may end the process
    }
    iced::application(App::boot, App::update, App::view)
        .executor::<Executor>()
        .title("Overdesk")
        .subscription(App::subscription)
        .exit_on_close_request(false) // closing hides the window; the tray menu quits
        .theme(App::theme)
        .window(window_settings())
        .font(include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice())
        .font(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf").as_slice())
        .default_font(INTER)
        .run()
}
