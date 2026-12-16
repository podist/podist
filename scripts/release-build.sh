#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Our release build (D82, D93): a clean clone of a commit, built with plain Gradle on Linux
# x86_64 in the same pinned image F-Droid builds in (not its tooling), so F-Droid's build of
# the same commit matches it byte for byte. Usage: scripts/release-build.sh [ref]
# Output: build/release/podist-<version>-unsigned.apk, and podist-<version>.apk signed with
# the keystore in $PODIST_KEYSTORE (key alias $PODIST_KEY_ALIAS, default "podist"; apksigner
# asks for the passwords) when it's set. Needs Docker; ~25 min on Apple silicon (emulated).
set -eu
cd "$(dirname "$0")/.."
repo=$(pwd)
ref=$(git rev-parse "${1:-HEAD}^{commit}") # a tag resolves to its commit
out=$repo/build/release
# The image scripts/fdroid-build.sh uses: bump both together, on purpose.
image=$(awk -F= '$1 == "image" { print $2 }' scripts/fdroid-build.sh)
ndk=$(awk '$1 == "ndk:" { print $2 }' fdroid/io.github.podist.app.yml)
cargo_ndk=$(sed -n 's/.*cargo install cargo-ndk --version \([^ ]*\) .*/\1/p' fdroid/io.github.podist.app.yml)
version=$(git show "$ref:rust/Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)

rm -rf "$out"
mkdir -p "$out"
echo "release build of $ref ($version) with NDK $ndk (log: build/release/build.log)"
docker run --rm --platform linux/amd64 \
  -v "$out:/out" -v "$repo:/podist-src:ro" -v podist-fdroid-cache:/root/.cache \
  -e NDK="$ndk" -e REF="$ref" -e CARGO_NDK="$cargo_ndk" -e OWNER="$(id -u):$(id -g)" \
  --entrypoint bash "$image" -c '
   trap "chown -R $OWNER /out" EXIT
   set -eu; . /etc/profile.d/bsenv.sh
   git config --global --add safe.directory "*"
   sdkmanager "ndk;$NDK" > /dev/null
   git clone -q /podist-src /work/podist && cd /work/podist && git checkout -q "$REF"
   curl -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none --profile minimal > /dev/null
   . "$HOME/.cargo/env"
   (cd rust && rustup toolchain install && cargo install cargo-ndk --version "$CARGO_NDK" --locked)
   cd android && ./gradlew --no-daemon :app:assembleRelease
   cp app/build/outputs/apk/release/app-release-unsigned.apk /out/' \
  > "$out/build.log" 2>&1 || { tail -40 "$out/build.log"; echo "release build FAILED"; exit 1; }
mv "$out/app-release-unsigned.apk" "$out/podist-$version-unsigned.apk"
if [ -n "${PODIST_KEYSTORE:-}" ]; then
  bt=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
  "$bt/apksigner" sign --ks "$PODIST_KEYSTORE" --ks-key-alias "${PODIST_KEY_ALIAS:-podist}" \
    --out "$out/podist-$version.apk" "$out/podist-$version-unsigned.apk"
  "$bt/apksigner" verify "$out/podist-$version.apk"
fi
ls -la "$out"/*.apk
