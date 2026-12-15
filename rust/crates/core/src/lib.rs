// SPDX-License-Identifier: GPL-3.0-or-later
//! podist core: library, feeds, database, search, artwork, downloads and policies.

pub mod artwork;
pub mod db;
pub mod download;
pub mod feed;
pub mod library;
pub mod net;
pub mod opml;
pub mod plan;
pub mod policy;
pub mod search;
pub mod skip;
pub mod stream;
#[cfg(test)]
mod test_http;
pub mod text;

/// The podist version, from the workspace manifest.
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_semver() {
        let parts: Vec<&str> = version().split('.').collect();
        assert_eq!(parts.len(), 3, "{}", version());
        assert!(
            parts.iter().all(|p| p.parse::<u32>().is_ok()),
            "{}",
            version()
        );
    }
}
