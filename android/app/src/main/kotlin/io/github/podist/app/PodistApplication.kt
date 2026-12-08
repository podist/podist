// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.app.Application
import io.github.podist.app.core.App
import io.github.podist.app.core.AppConfig
import io.github.podist.app.core.NativeInit
import io.github.podist.app.core.version

/** Creates the one Rust [App] for the process (01). */
class PodistApplication : Application() {
    lateinit var core: App
        private set

    override fun onCreate() {
        super.onCreate()
        NativeInit.init(this)
        core = App(AppConfig(userAgent = "podist/${version()} (+https://github.com/podist/podist)"))
    }
}
