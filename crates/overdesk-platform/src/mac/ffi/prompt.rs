// SPDX-License-Identifier: AGPL-3.0-only
//! The system's permission prompts: only the user can answer them, so no test can run this.

use objc2_core_graphics::{CGRequestListenEventAccess, CGRequestPostEventAccess};

/// Shows the system permission prompts for anything not yet granted.
pub fn request_permissions() {
    let (listen, post) = super::permissions();
    if !listen {
        CGRequestListenEventAccess();
    }
    if !post {
        CGRequestPostEventAccess();
    }
}
