// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.core

import android.content.Context

/**
 * The one JNI call (01): gives Rust the application [Context] so TLS can use Android's
 * trust store. Call once from `Application.onCreate`, before creating [App].
 */
object NativeInit {
    init {
        System.loadLibrary("podist_ffi")
    }

    /** Throws `RuntimeException` if the TLS verifier can't be set up. */
    @JvmStatic
    external fun init(context: Context)
}
