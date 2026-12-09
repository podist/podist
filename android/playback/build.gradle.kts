// SPDX-License-Identifier: GPL-3.0-or-later
// Background playback (05): the Media3 library service and RustPlayer.

plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ktlint)
}

android {
    namespace = "io.github.podist.app.playback"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }

    defaultConfig {
        minSdk = 28
    }

    lint {
        warningsAsErrors = true
        abortOnError = true
    }
}

dependencies {
    api(project(":bindings"))
    api(libs.media3.session)
    implementation(libs.coroutines.android)
    testImplementation(libs.junit)
}
