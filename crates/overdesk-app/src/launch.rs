// SPDX-License-Identifier: AGPL-3.0-only
//! Starting the app: the one place the app hands control to the windowing system. Everything
//! it calls is tested on its own; this file only wires the pieces and runs the event loop, which
//! no test can do.

use std::sync::{Arc, OnceLock};

use super::{
    App, Executor, Extension, Host, INTER, Inbox, Launch, Message, Spawn, free_report, log_panics, scale, sys,
};

/// Takes this user's single-instance lock, `false` when another copy of Overdesk holds it. Taken
/// once per process, so calling it again (as [`run_with`] does) returns the first answer. An
/// edition that does work before `run_with` (renewing a lease) calls it first and exits on `false`.
pub fn claim_single_instance() -> bool {
    static CLAIM: OnceLock<bool> = OnceLock::new();
    *CLAIM.get_or_init(sys::single_instance)
}

/// Runs the app: Inter as the default font, the brand theme, and the controller's state as a subscription.
/// `spawn` starts the controller, so another build can bring its own. The controller is chosen at
/// start-up, so a newly activated key applies after a restart.
pub fn run(spawn: Spawn) -> iced::Result {
    run_with(spawn, None)
}

/// Opens the window as [`run`] does, with the `extension` when given: its screens, its licence row and what it
/// says about the edition. Its [`startup`](Extension::startup) runs first, before the window exists. A window loop that
/// fails is told to the user and ends the process with status 1, after
/// [`on_start_failed`](Extension::on_start_failed).
pub fn run_with(spawn: Spawn, extension: Option<Arc<dyn Extension>>) -> iced::Result {
    log_panics();
    let report = extension.as_ref().map_or_else(free_report, |e| e.report(0));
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
    let (host, inbox) = match &extension {
        Some(extension) => {
            let (host, requests) = Host::channel();
            extension.startup(host.clone()); // may end the process
            (Some(host), Some(Inbox(Arc::new(tokio::sync::Mutex::new(requests)))))
        }
        None => (None, None),
    };
    #[cfg(target_os = "macos")]
    {
        let ext = extension.clone();
        sys::on_system_quit(&objc2_foundation::NSNotificationCenter::defaultCenter(), move || {
            super::system_quit(ext.as_deref());
        });
    }
    #[cfg(windows)]
    {
        let ext = extension.clone();
        overdesk_platform::win::ffi::on_session_end(move || {
            super::system_quit(ext.as_deref());
            // The Restart Manager (an installer) does not end the process itself, and the runtime has ended.
            std::process::exit(0);
        });
    }
    let on_failure = extension.clone();
    let launch = Launch {
        spawn,
        ext: extension,
        host,
        inbox,
    };
    /// The one window's view: whichever window asks, it is the app's screen.
    fn view(app: &App, _: iced::window::Id) -> iced::Element<'_, Message> {
        app.view()
    }
    // A daemon, not an application: it lives on with no window (the tray), and the app opens and closes the window itself.
    let result = iced::daemon(move || App::boot(&launch), App::update, view)
        .executor::<Executor>()
        .title(|_: &App, _| "Overdesk".to_owned())
        .subscription(App::subscription)
        .theme(|app: &App, _| app.theme())
        .scale_factor(|app: &App, _| scale(app.drawn))
        .font(include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice())
        .font(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf").as_slice())
        .default_font(INTER)
        .run();
    // An event loop or runtime that cannot start would otherwise reach only stderr, which a release build on Windows does
    // not have. (A window that cannot be made panics instead, which the log records.)
    if let Err(e) = &result {
        overdesk_proto::log::warn(format_args!("the window could not run: {e}"));
        if let Some(ext) = &on_failure {
            ext.on_start_failed();
        }
        overdesk_proto::log::flush();
        sys::start_failed(&format!("Overdesk could not open its window: {e}"));
    }
    result
}
