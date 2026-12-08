// SPDX-License-Identifier: GPL-3.0-or-later
//! podist core: library, feeds, database, search, artwork, downloads and policies.

/// The podist version, from the workspace manifest.
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_manifest() {
        assert_eq!(version(), "0.1.0");
    }
}
