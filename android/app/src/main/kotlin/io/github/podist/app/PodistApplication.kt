// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.app.Application
import android.content.pm.ApplicationInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Environment
import io.github.podist.app.core.App
import io.github.podist.app.core.AppConfig
import io.github.podist.app.core.AppException
import io.github.podist.app.core.NativeInit
import io.github.podist.app.core.NetworkInfo
import io.github.podist.app.core.SkipSettings
import io.github.podist.app.core.version
import io.github.podist.app.playback.PlayerEvents
import io.github.podist.app.playback.PodistCore
import io.github.podist.app.work.RefreshWorker
import io.github.podist.app.work.UserDownloads
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.flow.MutableStateFlow
import java.io.File

/** Creates the one Rust [App] for the process (01). */
class PodistApplication :
    Application(),
    PodistCore {
    override lateinit var core: App
        private set

    /** Rust's callbacks: player state and errors, as flows. */
    override val events = PlayerEvents()

    override val skipSettings = MutableStateFlow<SkipSettings?>(null)

    // App-specific external storage: no permission, removed with the app.
    override val downloadDir: File by lazy {
        getExternalFilesDir(Environment.DIRECTORY_PODCASTS) ?: filesDir.resolve("downloads")
    }

    /** Why Rust couldn't start (e.g. an unreadable database), shown instead of the UI. */
    var startupError: String? = null
        private set

    override val ready: Boolean
        // Also not before onCreate has made it: content providers start first (D86).
        get() = startupError == null && ::core.isInitialized

    /** Library state and navigation; lives as long as the process (see [LibraryModel]). */
    lateinit var library: LibraryModel
        private set

    /** Tells Rust whether the network is metered: playback downloads are paced there (05, D27). */
    private fun observeNetwork(core: App) {
        getSystemService(ConnectivityManager::class.java)?.registerDefaultNetworkCallback(
            object : ConnectivityManager.NetworkCallback() {
                // Kept through a loss: a dropout on mobile data isn't Wi-Fi.
                private var metered = false

                override fun onCapabilitiesChanged(
                    network: Network,
                    capabilities: NetworkCapabilities,
                ) {
                    metered = !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                    core.setNetwork(NetworkInfo(connected = true, metered = metered))
                }

                override fun onLost(network: Network) {
                    core.setNetwork(NetworkInfo(connected = false, metered = metered))
                }
            },
        )
    }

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
            // Debug builds log each skip press for smart-skip tuning (10, O15).
            core.setJumpLog((applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0)
            library = LibraryModel(core, MainScope()) { UserDownloads.start(this, it) }
            // Refresh and smart downloads in the background (04), every 6 h.
            RefreshWorker.schedule(this)
            observeNetwork(core)
        } catch (e: AppException) {
            // A crash here would loop on every launch with no message.
            startupError = e.message.orEmpty()
        }
    }
}
