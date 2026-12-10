// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.app.Application
import android.os.Environment
import io.github.podist.app.core.App
import io.github.podist.app.core.AppConfig
import io.github.podist.app.core.AppException
import io.github.podist.app.core.NativeInit
import io.github.podist.app.core.version
import io.github.podist.app.playback.PlayerEvents
import io.github.podist.app.playback.PodistCore
import io.github.podist.app.work.RefreshWorker
import io.github.podist.app.work.UserDownloads
import kotlinx.coroutines.MainScope
import java.io.File

/** Creates the one Rust [App] for the process (01). */
class PodistApplication :
    Application(),
    PodistCore {
    override lateinit var core: App
        private set

    /** Rust's callbacks: player state and errors, as flows. */
    override val events = PlayerEvents()

    // App-specific external storage: no permission, removed with the app.
    override val downloadDir: File by lazy {
        getExternalFilesDir(Environment.DIRECTORY_PODCASTS) ?: filesDir.resolve("downloads")
    }

    /** Why Rust couldn't start (e.g. an unreadable database), shown instead of the UI. */
    var startupError: String? = null
        private set

    override val ready: Boolean
        get() = startupError == null

    /** Library state and navigation; lives as long as the process (see [LibraryModel]). */
    lateinit var library: LibraryModel
        private set

    override fun onCreate() {
        super.onCreate()
        NativeInit.init(this)
        try {
            core =
                App(
                    AppConfig(
                        userAgent = "podist/${version()} (+https://github.com/podist/podist)",
                        // Private storage; userdata.db here is what backup will include (M3, 05).
                        dataDir = filesDir.path,
                        downloadDir = downloadDir.path,
                        searchUrl = null,
                    ),
                    events,
                )
            library = LibraryModel(core, MainScope()) { UserDownloads.start(this, it) }
            // Refresh and smart downloads in the background (04), every 6 h.
            RefreshWorker.schedule(this)
        } catch (e: AppException) {
            // A crash here would loop on every launch with no message.
            startupError = e.message.orEmpty()
        }
    }
}
