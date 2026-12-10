// SPDX-License-Identifier: GPL-3.0-or-later
// Background work (04, 05): periodic refresh and smart downloads.

plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ktlint)
}

android {
    namespace = "io.github.podist.app.work"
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
    implementation(project(":playback"))
    implementation(libs.work.runtime)
    implementation(libs.coroutines.android)
}
