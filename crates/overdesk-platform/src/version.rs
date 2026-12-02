// SPDX-License-Identifier: AGPL-3.0-only
//! The operating system's name and version as a person reads it, for logs and bug reports.

/// This computer's OS and version: `macOS 15.2`, `Windows 11 (build 26100)`, the distribution's
/// pretty name on Linux, `FreeBSD 14.1-RELEASE` on the BSDs. Never fails: when the system will
/// not say, it is the bare OS name (`std::env::consts::OS`). May block briefly (a file read or a process).
pub fn os_version() -> String {
    or_os_name(read())
}

/// `version`, or the bare OS name when the system would not say.
fn or_os_name(version: Option<String>) -> String {
    version.unwrap_or_else(|| std::env::consts::OS.to_owned())
}

/// The version the system reports, if it does.
fn read() -> Option<String> {
    #[cfg(target_os = "macos")]
    return mac();
    #[cfg(windows)]
    return windows();
    #[cfg(target_os = "linux")]
    return std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| pretty_name(&text));
    #[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
    return std::process::Command::new("/usr/bin/uname")
        .arg("-sr")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());
    #[cfg(not(any(
        target_os = "macos",
        windows,
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd"
    )))]
    None
}

/// The `PRETTY_NAME` of an `os-release` file, without its quotes.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))] // only Linux reads the file
fn pretty_name(os_release: &str) -> Option<String> {
    os_release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|v| !v.is_empty())
}

/// `Windows 11 (build N)` from 22000 on, else `Windows 10 (build N)`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // only Windows asks the system for a build
fn windows_name(build: u32) -> String {
    format!("Windows {} (build {build})", if build >= 22_000 { 11 } else { 10 })
}

/// `macOS <kern.osproductversion>`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // one `sysctlbyname` call; its invariant is stated at the call
fn mac() -> Option<String> {
    use std::ffi::{c_char, c_int, c_void};
    unsafe extern "C" {
        /// libSystem's named sysctl read.
        fn sysctlbyname(
            name: *const c_char,
            old: *mut c_void,
            old_len: *mut usize,
            new: *mut c_void,
            new_len: usize,
        ) -> c_int;
    }
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: the name is NUL-terminated; `buf` is writable for `len` bytes, which the call
    // updates to the bytes written; no new value is set (null, 0).
    let rc = unsafe {
        sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    mac_name(rc, buf.get(..len)?)
}

/// `macOS <text>` for the `sysctl` status `rc` and the bytes it wrote: `None` for a failure, an
/// empty answer or text that is not UTF-8.
#[cfg(any(target_os = "macos", test))]
fn mac_name(rc: i32, written: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(written).ok()?.trim_end_matches('\0');
    (rc == 0 && !text.is_empty()).then(|| format!("macOS {text}"))
}

/// `RtlGetVersion`'s build number, as [`windows_name`].
#[cfg(windows)]
#[allow(unsafe_code)] // one `RtlGetVersion` call; its invariant is stated at the call
fn windows() -> Option<String> {
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    // SAFETY: an all-zero OSVERSIONINFOW is a valid value (integers and a wide-char array).
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
    // SAFETY: `info` is writable and its size field is set, as the call requires.
    let status = unsafe { RtlGetVersion(&mut info) };
    (status == 0).then(|| windows_name(info.dwBuildNumber))
}

#[cfg(test)]
mod tests;
