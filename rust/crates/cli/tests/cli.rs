// SPDX-License-Identifier: GPL-3.0-or-later
#![expect(clippy::expect_used, reason = "test helper outside #[test] fns")]

use std::process::Command;

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_podist-cli"))
        .args(args)
        .output()
        .expect("run podist-cli")
}

#[test]
fn prints_version() {
    let out = cli(&[]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("podist {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn bad_arguments_print_usage() {
    let out = cli(&["play"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("at least one file") && err.contains("usage:"),
        "{err}"
    );
}

/// A missing file fails before any audio device is opened (works on machines without one).
#[test]
fn missing_file_fails_cleanly() {
    let out = cli(&["play", "/nonexistent/episode.mp3"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("/nonexistent/episode.mp3"));
}
