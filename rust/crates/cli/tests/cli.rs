// SPDX-License-Identifier: GPL-3.0-or-later

use std::process::Command;

#[test]
fn prints_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_podist-cli"))
        .output()
        .expect("run podist-cli");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("podist {}\n", env!("CARGO_PKG_VERSION"))
    );
}
