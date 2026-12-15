// SPDX-License-Identifier: GPL-3.0-or-later
// Builds the Rust library with cargo-ndk and generates its Kotlin bindings with UniFFI
// (01: nothing generated is committed). Also builds the vendored Kotlin half of
// rustls-platform-verifier (D30).

import org.gradle.process.ExecOperations
import java.io.ByteArrayOutputStream
import java.security.MessageDigest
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

/**
 * The Rust crates the app ships, with their licenses (About › third-party licenses, 06): the
 * normal dependencies of podist-ffi for Android, from `cargo metadata`, as an asset. Our own
 * crates (path dependencies) aren't listed.
 */
abstract class RustLicensesTask : DefaultTask() {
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

        fun cargoOut(vararg args: String): String {
            val out = ByteArrayOutputStream()
            exec.exec {
                workingDir = rust
                environment("PATH", searchPath.get())
                standardOutput = out
                commandLine(listOf(cargo.get()) + args)
            }
            return out.toString()
        }
        // What the library links on each Android target: normal dependencies, no proc-macros
        // or build tools (cargo tree resolves features per package, as the build does).
        val shipped = sortedSetOf<String>()
        for (triple in CargoNdkTask.ABI_TRIPLES.values) {
            cargoOut(
                "tree",
                "-p",
                "podist-ffi",
                "-e",
                "normal,no-proc-macro",
                "--target",
                triple,
                "--prefix",
                "none",
                "--format",
                "{p}",
                "--locked",
            ).lineSequence()
                .map { it.removeSuffix(" (*)").trim() }
                .filter { it.isNotEmpty() }
                .forEach { line ->
                    val parts = line.split(" ")
                    shipped.add(parts[0] + " " + parts[1].removePrefix("v"))
                }
        }
        @Suppress("UNCHECKED_CAST")
        val meta =
            groovy.json.JsonSlurper().parseText(cargoOut("metadata", "--format-version", "1", "--locked")) as Map<String, Any?>
        val packages =
            (meta["packages"] as List<Map<String, Any?>>)
                .filter { it["source"] != null } // our own crates aren't listed
                .associateBy { "${it["name"]} ${it["version"]}" }
        val listed =
            shipped
                .mapNotNull { packages[it] }
                .sortedWith(compareBy({ (it["name"] as String).lowercase() }, { it["version"] as String }))
        // Each crate's license files (MIT, BSD and Apache ask for their text with the
        // software): LICENSE, COPYING, COPYRIGHT, NOTICE, UNLICENSE and the like, and the one
        // its manifest names; shared texts stored once by their hash.
        val licenseFile = Regex("(?i)^(licen[cs]e|copying|copyright|notice|unlicense)([-._].*)?$")
        val texts = sortedMapOf<String, String>()
        val crates =
            listed.map {
                val dir = File(it["manifest_path"] as String).parentFile
                val named = (it["license_file"] as String?)?.let { f -> dir.resolve(f) }
                val files =
                    (dir.listFiles().orEmpty().filter { f -> f.isFile && licenseFile.matches(f.name) } + listOfNotNull(named))
                        .filter { f -> f.isFile }
                        .distinctBy { f -> f.canonicalPath }
                        .sortedBy { f -> f.name }
                val keys =
                    files.map { f ->
                        val text = f.readText()
                        val key =
                            MessageDigest
                                .getInstance("SHA-256")
                                .digest(text.toByteArray())
                                .take(8)
                                .joinToString("") { b -> "%02x".format(b) }
                        texts[key] = text
                        key
                    }
                mapOf(
                    "name" to it["name"],
                    "version" to it["version"],
                    "license" to (it["license"] ?: ""),
                    "repository" to (it["repository"] ?: ""),
                    "texts" to keys,
                )
            }
        val out = outputDir.get().asFile
        out.deleteRecursively()
        out.mkdirs()
        out
            .resolve("rust_licenses.json")
            .writeText(groovy.json.JsonOutput.toJson(mapOf("crates" to crates, "texts" to texts)))
    }
}

val rustLicenses =
    tasks.register<RustLicensesTask>("rustLicenses") {
        sources.from(rustSources)
        rustDir.set(rustRoot)
        searchPath.set(pathWithCargo())
        cargo.set(cargoExecutable())
        outputDir.set(layout.buildDirectory.dir("generated/rustLicenses"))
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
        variant.sources.assets?.addGeneratedSourceDirectory(rustLicenses, RustLicensesTask::outputDir)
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
