# Vendored: rustls-platform-verifier Android component

The Kotlin half of [rustls-platform-verifier](https://github.com/rustls/rustls-platform-verifier),
built from source by our Gradle build instead of upstream's prebuilt AAR (D30), so F-Droid can
build podist from source.

- Upstream tag: `v/0.7.1`, commit `252e25161a91af476cbea620e29d277592d27ec7`
- Upstream paths (under `android/rustls-platform-verifier/src/main/`):
  - `java/org/rustls/platformverifier/CertificateVerifier.kt` → `kotlin/...`
  - `res/xml/network_security_config.xml` → `res/xml/`
- License: MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE` from the repo root)
- Files are byte-identical to upstream; `SHA256SUMS` lets `scripts/check-vendored.sh` verify it.

Our side, outside this folder:
- `../../main/kotlin/org/rustls/platformverifier/BuildConfig.kt` replaces upstream's
  generated `BuildConfig` (`TEST = false`).
- `../../../consumer-rules.pro` carries upstream's keep rules minus its app-wide
  `-dontobfuscate` and `-keepattributes`.
- `../../main/AndroidManifest.xml` applies the network security config, as upstream's does.
- `../../../lint.xml` silences `ObsoleteSdkInt` for this folder only.

## Updating
`scripts/check-vendored.sh` fails when `rust/Cargo.lock` moves to a new
rustls-platform-verifier version. Then:
1. Fetch the files above at the new tag; diff against these to review what changed.
2. Update `VERSION`, `SHA256SUMS` and the tag/commit above.
3. Compare upstream's `proguard-rules.pro`, `AndroidManifest.xml` and any new uses of
   `BuildConfig` with our side; adjust.
4. Run the HTTPS check on a device, including a bad-certificate URL.
