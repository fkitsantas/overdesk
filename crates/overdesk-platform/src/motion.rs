// SPDX-License-Identifier: AGPL-3.0-only
//! Whether the user asked the operating system for less motion.

/// `true` when the OS says to cut animation (macOS "Reduce motion", Windows "Animation effects"
/// off, the desktop portal's reduced-motion or GNOME's `enable-animations` off). `false` when it
/// does not say, or the question cannot be asked. Read-only; may block briefly on Linux (D-Bus,
/// at most one second), so call it off the UI thread.
pub fn reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    return objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    });
    #[cfg(windows)]
    return windows();
    #[cfg(target_os = "linux")]
    return linux();
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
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
#[cfg(target_os = "linux")]
fn linux() -> bool {
    use ashpd::desktop::settings::{ReducedMotion, Settings};
    use std::time::Duration;
    let ask = async {
        // Its own connection: `Settings::new` may create the one ashpd shares with the Wayland adapters for
        // the life of the process, and that one would close with the runtime below.
        let bus = ashpd::zbus::Connection::session().await.ok()?;
        let settings = Settings::with_connection(bus).await.ok()?;
        if matches!(settings.reduced_motion().await, Ok(ReducedMotion::ReducedMotion)) {
            return Some(true);
        }
        let animations = settings
            .read::<bool>("org.gnome.desktop.interface", "enable-animations")
            .await
            .ok()?;
        Some(!animations)
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    rt.block_on(async { tokio::time::timeout(Duration::from_secs(1), ask).await })
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[cfg(test)]
mod tests;
