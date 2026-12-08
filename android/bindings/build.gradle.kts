// SPDX-License-Identifier: GPL-3.0-or-later
// Builds the Rust library with cargo-ndk and generates its Kotlin bindings with UniFFI
// (01: nothing generated is committed). Also builds the vendored Kotlin half of
// rustls-platform-verifier (D30).

import org.gradle.process.ExecOperations
import javax.inject.Inject

plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ktlint)
}

val rustRoot: Directory = layout.projectDirectory.dir("../../rust")

// Every input that changes the native library or its bindings.
val rustSources =
    files(
        rustRoot.dir("crates").asFileTree.matching { exclude("**/target/**") },
        rustRoot.file("Cargo.toml"),
        rustRoot.file("Cargo.lock"),
        rustRoot.file("rust-toolchain.toml"),
    )

// `cargo` on PATH, falling back to rustup's default location (IDE-launched daemons often
// lack ~/.cargo/bin).
fun pathWithCargo(): String = listOfNotNull(System.getenv("PATH"), "${System.getProperty("user.home")}/.cargo/bin").joinToString(":")

abstract class CargoNdkTask : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Input abstract val abis: ListProperty<String>

    @get:Input abstract val minSdk: Property<Int>

    @get:Internal abstract val rustDir: DirectoryProperty

    @get:Internal abstract val ndkDir: DirectoryProperty

    @get:Internal abstract val searchPath: Property<String>

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun build() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        exec.exec {
            workingDir = rustDir.get().asFile
            environment("ANDROID_NDK_HOME", ndkDir.get().asFile.path)
            environment("PATH", searchPath.get())
            commandLine(
                listOf("cargo", "ndk", "--platform", minSdk.get().toString()) +
                    abis.get().flatMap { listOf("-t", it) } +
                    listOf("-o", out.path, "build", "-p", "podist-ffi", "--lib", "--release", "--locked"),
            )
        }
    }
}

abstract class UniffiBindgenTask : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal abstract val rustDir: DirectoryProperty

    @get:Internal abstract val searchPath: Property<String>

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun generate() {
        val rust = rustDir.get().asFile
        val out = outputDir.get().asFile
        out.deleteRecursively()
        val hostLib = if (System.getProperty("os.name").startsWith("Mac")) "libpodist_ffi.dylib" else "libpodist_ffi.so"
        // One host (debug) build gives both the library to read and the generator binary.
        exec.exec {
            workingDir = rust
            environment("PATH", searchPath.get())
            commandLine("cargo", "build", "-p", "podist-ffi", "--features", "bindgen", "--locked")
        }
        exec.exec {
            workingDir = rust
            commandLine(
                rust.resolve("target/debug/uniffi-bindgen").path,
                "generate",
                "--library",
                rust.resolve("target/debug/$hostLib").path,
                "--language",
                "kotlin",
                "--no-format",
                "--out-dir",
                out.path,
            )
        }
    }
}

val cargoNdk =
    tasks.register<CargoNdkTask>("cargoNdk") {
        sources.from(rustSources)
        abis.set(listOf("arm64-v8a", "armeabi-v7a", "x86_64"))
        minSdk.set(28)
        rustDir.set(rustRoot)
        ndkDir.set(androidComponents.sdkComponents.ndkDirectory)
        searchPath.set(pathWithCargo())
        outputDir.set(layout.buildDirectory.dir("generated/rustJniLibs"))
    }

val uniffiBindgen =
    tasks.register<UniffiBindgenTask>("uniffiBindgen") {
        sources.from(rustSources)
        rustDir.set(rustRoot)
        searchPath.set(pathWithCargo())
        outputDir.set(layout.buildDirectory.dir("generated/uniffi"))
    }

android {
    namespace = "io.github.podist.app.core"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }
    ndkVersion = "30.0.16248370"

    defaultConfig {
        minSdk = 28
        consumerProguardFiles("consumer-rules.pro")
    }

    sourceSets {
        getByName("main") {
            kotlin.directories.add("src/vendor/rustls-platform-verifier/kotlin")
            res.directories.add("src/vendor/rustls-platform-verifier/res")
        }
    }

    lint {
        warningsAsErrors = true
        abortOnError = true
    }
}

androidComponents {
    onVariants { variant ->
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargoNdk, CargoNdkTask::outputDir)
        variant.sources.kotlin?.addGeneratedSourceDirectory(uniffiBindgen, UniffiBindgenTask::outputDir)
    }
}

ktlint {
    filter {
        exclude { it.file.path.contains("/build/") || it.file.path.contains("/src/vendor/") }
    }
}

dependencies {
    implementation(libs.jna) { artifact { type = "aar" } }
    implementation(libs.coroutines.core)
}
