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

    // Unit tests run without Android: its stubs (Bundle for browse items' extras) return
    // defaults instead of throwing. What's checked is the pure logic around them.
    testOptions { unitTests.isReturnDefaultValues = true }

    lint {
        warningsAsErrors = true
        abortOnError = true
        // "A newer version exists" checks ask the network: they fail an unchanged tree
        // whenever something upstream releases. Updates are their own changes.
        disable += setOf("NewerVersionAvailable", "AndroidGradlePluginVersion", "GradleDependency")
    }
}

dependencies {
    api(project(":bindings"))
    api(libs.media3.session)
    implementation(libs.coroutines.android)
    testImplementation(libs.junit)
}
