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

// rustup's default bin dir, appended to PATH: IDE-launched Gradle daemons often lack it.
val cargoBin = "${System.getProperty("user.home")}/.cargo/bin"

fun pathWithCargo(): String = listOfNotNull(System.getenv("PATH"), cargoBin).joinToString(":")

// Gradle resolves an executable with its own PATH, not the child's, so find cargo here.
fun cargoExecutable(): String =
    pathWithCargo()
        .split(":")
        .map { File(it, "cargo") }
        .firstOrNull { it.canExecute() }
        ?.path ?: "cargo"

abstract class CargoNdkTask : DefaultTask() {
    companion object {
        // Android ABI → Rust target triple (what cc reads in CFLAGS_<triple>).
        val ABI_TRIPLES =
            mapOf(
                "arm64-v8a" to "aarch64-linux-android",
                "armeabi-v7a" to "armv7-linux-androideabi",
                "x86_64" to "x86_64-linux-android",
            )
    }

    @get:Inject abstract val exec: ExecOperations

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Input abstract val abis: ListProperty<String>

    @get:Input abstract val minSdk: Property<Int>

    /** An input so that changing `ndkVersion` rebuilds the libraries. */
    @get:Input abstract val ndkVersion: Property<String>

    @get:Internal abstract val rustDir: DirectoryProperty

    @get:Internal abstract val ndkDir: DirectoryProperty

    @get:Internal abstract val cargo: Property<String>

    @get:Internal abstract val searchPath: Property<String>

    @get:Internal abstract val cargoHome: Property<String>

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun build() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        // Reproducible output (01): map machine-specific paths (crate registry, checkout, NDK)
        // to fixed names, for Rust panic locations and C/C++ __FILE__ strings alike.
        val ndk = ndkDir.get().asFile.path
        val maps =
            mapOf(cargoHome.get() to "/cargo", rustDir.get().asFile.path to "/podist", ndk to "/ndk")
        // Shell-quoted (with CC_SHELL_ESCAPED_FLAGS) so paths containing spaces stay one flag.
        val ccFlags =
            maps.entries.joinToString(" ") { (from, to) ->
                "'" + "-ffile-prefix-map=$from=$to".replace("'", "'\\''") + "'"
            }
        exec.exec {
            workingDir = rustDir.get().asFile
            environment("ANDROID_NDK_HOME", ndk)
            environment("PATH", searchPath.get())
            // Replaces any RUSTFLAGS or cargo-config rustflags for this build (01).
            environment(
                "CARGO_ENCODED_RUSTFLAGS",
                maps.entries.joinToString("\u001f") { (from, to) -> "--remap-path-prefix=$from=$to" },
            )
            // Per-target keys only: plain CFLAGS would also reach host-side C builds, where
            // cargo-ndk adds the Android --target flag to it.
            environment("CC_SHELL_ESCAPED_FLAGS", "1")
            for (triple in abis.get().map(ABI_TRIPLES::getValue)) {
                environment("CFLAGS_$triple", ccFlags)
                environment("CXXFLAGS_$triple", ccFlags)
            }
            commandLine(
                listOf(cargo.get(), "ndk", "--platform", minSdk.get().toString()) +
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

    @get:Internal abstract val cargo: Property<String>

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun generate() {
        val rust = rustDir.get().asFile
        val out = outputDir.get().asFile
        out.deleteRecursively()
        val hostLib = if (System.getProperty("os.name").startsWith("Mac")) "libpodist_ffi.dylib" else "libpodist_ffi.so"
        // Explicit, so CARGO_TARGET_DIR or a cargo config can't move the outputs we read.
        val targetDir = rust.resolve("target")
        // One host (debug) build gives both the library to read and the generator binary.
        exec.exec {
            workingDir = rust
            environment("PATH", searchPath.get())
            commandLine(
                cargo.get(),
                "build",
                "-p",
                "podist-ffi",
                "--features",
                "bindgen",
                "--locked",
                "--target-dir",
                targetDir.path,
            )
        }
        exec.exec {
            workingDir = rust
            environment("PATH", searchPath.get()) // the generator runs `cargo metadata`
            commandLine(
                targetDir.resolve("debug/uniffi-bindgen").path,
                "generate",
                "--library",
                targetDir.resolve("debug/$hostLib").path,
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
        ndkVersion.set(android.ndkVersion)
        ndkDir.set(androidComponents.sdkComponents.ndkDirectory)
        searchPath.set(pathWithCargo())
        cargo.set(cargoExecutable())
        cargoHome.set(System.getenv("CARGO_HOME") ?: "${System.getProperty("user.home")}/.cargo")
        outputDir.set(layout.buildDirectory.dir("generated/rustJniLibs"))
    }

val uniffiBindgen =
    tasks.register<UniffiBindgenTask>("uniffiBindgen") {
        sources.from(rustSources)
        rustDir.set(rustRoot)
        searchPath.set(pathWithCargo())
        cargo.set(cargoExecutable())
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
        // "A newer version exists" checks ask the network: they fail an unchanged tree
        // whenever something upstream releases. Updates are their own changes.
        disable += setOf("NewerVersionAvailable", "AndroidGradlePluginVersion", "GradleDependency")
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
