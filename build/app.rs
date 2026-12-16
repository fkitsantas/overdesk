// SPDX-License-Identifier: AGPL-3.0-only
//! The app binaries' build script (the open and the Pro app): `free_unix` as in `free_unix.rs`, and on Windows the
//! app icon linked into the exe, which Explorer, the Start menu, shortcuts and Installed apps show. The icon is taken
//! in with `include_bytes!` (so a new one rebuilds this script) and written with its one-line `.rc` to `OUT_DIR`.
//! The resource compiler is rc.exe on Windows, `windres` or `llvm-rc` elsewhere (`RC` names another, e.g.
//! `scripts/cross/zrc`). A release build fails without one; a debug build (clippy, tests) warns and goes on.

#[allow(dead_code)] // its `main` is the other crates' build script
#[path = "free_unix.rs"]
mod free_unix;

/// The app icon, 16 to 256 pixels.
const ICON: &[u8] = include_bytes!("../assets/brand/icons/app-icon.ico");

/// Sets `free_unix` and, for Windows, links the icon.
fn main() {
    println!("cargo::rerun-if-env-changed=RC");
    free_unix::cfg();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    std::fs::write(out.join("app-icon.ico"), ICON).expect("OUT_DIR is writable");
    let rc = out.join("overdesk.rc");
    std::fs::write(&rc, "1 ICON \"app-icon.ico\"\n").expect("OUT_DIR is writable");
    use embed_resource::CompilationResult as Built;
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    match embed_resource::compile(&rc, embed_resource::NONE) {
        Built::NotWindows | Built::Ok => {}
        missed if release => panic!("a release exe must carry the app icon: {missed}"),
        missed => println!("cargo::warning=no app icon in this exe: {missed}"),
    }
}
