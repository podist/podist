// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.app.Application
import io.github.podist.app.core.App
import io.github.podist.app.core.AppConfig
import io.github.podist.app.core.NativeInit
import io.github.podist.app.core.version
import io.github.podist.app.playback.PlayerEvents
import io.github.podist.app.playback.PodistCore

/** Creates the one Rust [App] for the process (01). */
class PodistApplication :
    Application(),
    PodistCore {
    override lateinit var core: App
        private set

    /** Rust's callbacks: player state and errors, as flows. */
    override val events = PlayerEvents()

    override fun onCreate() {
        super.onCreate()
        NativeInit.init(this)
        core =
            App(
                AppConfig(
                    userAgent = "podist/${version()} (+https://github.com/podist/podist)",
                    // Private storage; userdata.db here is what backup will include (M3, 05).
                    dataDir = filesDir.path,
                ),
                events,
            )
    }
}
