// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import io.github.podist.app.core.App

/** What the playback service needs from the process; the `Application` provides it. */
interface PodistCore {
    /** The one Rust [App] for the process (01). */
    val core: App

    /** Rust's callbacks as flows. */
    val events: PlayerEvents
}
