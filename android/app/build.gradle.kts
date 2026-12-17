// SPDX-License-Identifier: GPL-3.0-or-later

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.ktlint)
    // Third-party licenses (About, 06): the list of what the app ships, from Gradle's own
    // dependency data, offline (F-Droid builds without network).
    alias(libs.plugins.aboutlibraries)
}

aboutLibraries {
    offlineMode = true
}

android {
    namespace = "io.github.podist.app"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }

    defaultConfig {
        applicationId = "io.github.podist.app" // never change (CLAUDE.md)
        minSdk = 28
        targetSdk = 37
        versionCode = 1
        versionName = "0.1.0"
        // The ABIs we build Rust for (01). Without this, JNA's extra ABIs (x86, mips, ...)
        // would make Android pick a folder that lacks libpodist_ffi.so.
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
        }
    }

    buildFeatures {
        compose = true
    }

    lint {
        warningsAsErrors = true
        abortOnError = true
        // "A newer version exists" checks ask the network: they fail an unchanged tree
        // whenever something upstream releases. Updates are their own changes.
        disable += setOf("NewerVersionAvailable", "AndroidGradlePluginVersion", "GradleDependency")
        checkDependencies = true
    }
}

dependencies {
    implementation(project(":bindings"))
    implementation(project(":playback"))
    implementation(project(":work"))
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.foundation)
    implementation(libs.activity.compose)
    implementation(libs.coroutines.android)
    implementation(libs.aboutlibraries.core)
    testImplementation(libs.junit)
}
