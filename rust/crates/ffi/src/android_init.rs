// SPDX-License-Identifier: GPL-3.0-or-later
//! The one JNI function (01, D16). UniFFI loads the library through JNA, which never hands
//! Rust the JVM or a `Context`; rustls-platform-verifier needs both. Kotlin calls
//! `NativeInit.init(applicationContext)` once, before creating `App`.

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JObject};

/// Failures and panics become a `RuntimeException` in Kotlin instead of aborting.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_podist_app_core_NativeInit_init<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    context: JObject<'caller>,
) {
    env.with_env(|env| rustls_platform_verifier::android::init_with_env(env, context))
        .resolve::<ThrowRuntimeExAndDefault>();
}
