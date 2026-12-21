// SPDX-License-Identifier: GPL-3.0-or-later

import org.gradle.process.ExecOperations
import java.io.ByteArrayOutputStream
import javax.inject.Inject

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

/**
 * What About shows of the build (D104): the commit, whether the tree had uncommitted
 * changes, and when. A clean build's time is its commit's, so a release stays byte for
 * byte the same wherever it's built (D82); a dirty build's is the clock's. Written as an
 * asset, not BuildConfig, so the clock changes only packaging, not the Kotlin build. Without
 * git (no `.git`, say), all three are empty and About says so.
 */
abstract class BuildInfoTask : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations

    @get:Internal abstract val repoDir: DirectoryProperty

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    companion object {
        /** What `fdroid build` deletes from its checkout (seen in its log, 2026-12-21). */
        val FDROID_REMOVES =
            listOf(
                "android/gradlew",
                "android/gradlew.bat",
                "android/gradle/wrapper/gradle-wrapper.jar",
                "android/gradle/gradle-daemon-jvm.properties",
            )
    }

    @TaskAction
    fun generate() {
        fun git(vararg args: String): String? {
            val out = ByteArrayOutputStream()
            val result =
                try {
                    exec.exec {
                        workingDir = repoDir.get().asFile
                        standardOutput = out
                        errorOutput = ByteArrayOutputStream()
                        isIgnoreExitValue = true
                        commandLine(listOf("git") + args)
                    }
                } catch (e: Exception) {
                    return null
                }
            return if (result.exitValue == 0) out.toString().trim() else null
        }
        val commit = git("rev-parse", "--short=12", "HEAD")
        // New files count too (ignored ones don't); the Gradle files F-Droid's scanner
        // deletes don't, or its build of a clean tag would read dirty.
        val dirty =
            commit != null &&
                git("status", "--porcelain", "--", ".", *FDROID_REMOVES.map { ":(top,exclude)$it" }.toTypedArray())
                    .orEmpty()
                    .isNotEmpty()
        val time =
            when {
                commit == null -> null
                dirty -> System.currentTimeMillis() / 1000
                else -> git("log", "-1", "--format=%ct")?.toLongOrNull()
            }
        val out = outputDir.get().asFile
        out.deleteRecursively()
        out.mkdirs()
        out.resolve("build_info.properties").writeText(
            "commit=${commit.orEmpty()}\ndirty=$dirty\ntime=${time ?: ""}\n",
        )
    }
}

val buildInfo =
    tasks.register<BuildInfoTask>("buildInfo") {
        repoDir.set(layout.projectDirectory.dir("../.."))
        outputDir.set(layout.buildDirectory.dir("generated/buildInfo"))
        // The tree can change with no input Gradle sees: look each build. Same content, and
        // what packages it stays up to date.
        outputs.upToDateWhen { false }
    }

androidComponents {
    onVariants { variant ->
        variant.sources.assets?.addGeneratedSourceDirectory(buildInfo, BuildInfoTask::outputDir)
    }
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
