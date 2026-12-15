// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import io.github.podist.app.core.App
import io.github.podist.app.core.SkipSettings
import kotlinx.coroutines.flow.MutableStateFlow
import java.io.File

/** What the playback service needs from the process; the `Application` provides it. */
interface PodistCore {
    /** Whether [core] exists: false if Rust couldn't start. */
    val ready: Boolean

    /** The one Rust [App] for the process (01); only when [ready]. */
    val core: App

    /** Rust's callbacks as flows. */
    val events: PlayerEvents

    /** Where episodes are downloaded (also where free space is measured, 04). */
    val downloadDir: File

    /**
     * The skip settings (10) as last read or changed: the notification's skip buttons show
     * the steps. Null until read.
     */
    val skipSettings: MutableStateFlow<SkipSettings?>
}
