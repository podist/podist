// SPDX-License-Identifier: GPL-3.0-or-later
//! Generates the Kotlin bindings. Run by Gradle; needs `--features bindgen`.

fn main() {
    uniffi::uniffi_bindgen_main();
}
