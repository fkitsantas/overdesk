// SPDX-License-Identifier: AGPL-3.0-only
//! What the operating system says about the look of the window: less motion, and on FreeBSD and OpenBSD
//! the dark colour scheme.

/// `true` when the OS says to cut animation (macOS "Reduce motion", Windows "Animation effects"
/// off, the desktop portal's reduced-motion or GNOME's `enable-animations` off). `false` when it
/// does not say, or the question cannot be asked. Read-only; may block briefly on Linux and the BSDs
/// (D-Bus, at most one second), so call it off the UI thread.
pub fn reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    return objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    });
    #[cfg(windows)]
    return windows();
    #[cfg(free_unix)]
    return portal();
    #[cfg(not(any(target_os = "macos", windows, free_unix)))]
    false
}

/// `SPI_GETCLIENTAREAANIMATION`: whether the user keeps "Animation effects" on.
#[cfg(windows)]
#[allow(unsafe_code)] // one SystemParametersInfoW call writing a BOOL into a local
fn windows() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
    let mut on: i32 = 1;
    // SAFETY: for this action `pvParam` is a pointer to a BOOL (i32), which `on` is and outlives the call.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    ok != 0 && on == 0
}

/// The desktop portal's `reduced-motion`, or GNOME's `enable-animations` switched off. Both are asked:
/// GNOME's portal answers "no preference" to the first whatever the second says.
#[cfg(free_unix)]
fn portal() -> bool {
    use ashpd::desktop::settings::ReducedMotion;
    ask_portal(async |settings| {
        if matches!(settings.reduced_motion().await, Ok(ReducedMotion::ReducedMotion)) {
            return Some(true);
        }
        let animations = settings
            .read::<bool>("org.gnome.desktop.interface", "enable-animations")
            .await
            .ok()?;
        Some(!animations)
    })
    .unwrap_or(false)
}

/// Whether the desktop portal's colour scheme is dark; `None` when it cannot be asked. Only FreeBSD and
/// OpenBSD ask here (the window toolkit detects it elsewhere). Blocks as [`reduce_motion`] does.
#[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
pub fn prefers_dark() -> Option<bool> {
    use ashpd::desktop::settings::ColorScheme;
    ask_portal(async |settings| Some(settings.color_scheme().await.ok()? == ColorScheme::PreferDark))
}

/// What `ask` reads from the desktop's Settings portal; `None` when it cannot be reached within a second.
#[cfg(free_unix)]
fn ask_portal<T>(ask: impl AsyncFnOnce(ashpd::desktop::settings::Settings) -> Option<T>) -> Option<T> {
    use ashpd::desktop::settings::Settings;
    use std::time::Duration;
    let ask = async {
        // Its own connection: `Settings::new` may create the one ashpd shares with the Wayland adapters for
        // the life of the process, and that one would close with the runtime below.
        let bus = ashpd::zbus::Connection::session().await.ok()?;
        ask(Settings::with_connection(bus).await.ok()?).await
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    rt.block_on(async { tokio::time::timeout(Duration::from_secs(1), ask).await })
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests;
