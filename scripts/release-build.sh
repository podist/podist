#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Our release build (D82, D93): a clean clone of a commit, built with plain Gradle on Linux
# x86_64 in the same pinned image F-Droid builds in (not its tooling), so F-Droid's build of
# the same commit matches it byte for byte. Usage: scripts/release-build.sh [ref]
# The image, NDK, rustup and cargo-ndk versions come from that commit's recipe (its last Builds
# entry) and scripts/fdroid-build.sh, so an older tag rebuilds with its own toolchain.
# Output: build/release/podist-<version>-unsigned.apk, and podist-<version>.apk signed with
# the keystore in $PODIST_KEYSTORE (key alias $PODIST_KEY_ALIAS, default "podist"; apksigner
# asks for the passwords) when it's set. Needs Docker; ~25 min on Apple silicon (emulated).
set -eu
# Before the cd below: a relative keystore path means where the command was run.
keystore=${PODIST_KEYSTORE:+$(cd "$(dirname "$PODIST_KEYSTORE")" && pwd)/$(basename "$PODIST_KEYSTORE")}
cd "$(dirname "$0")/.."
repo=$(pwd)
ref=$(git rev-parse "${1:-HEAD}^{commit}") # a tag resolves to its commit
out=$repo/build/release
recipe=$(git show "$ref:fdroid/io.github.podist.app.yml")
image=$(git show "$ref:scripts/fdroid-build.sh" | awk -F= '$1 == "image" { print $2 }')
ndk=$(printf '%s\n' "$recipe" | awk '$1 == "ndk:" { v = $2 } END { print v }')
rustup=$(printf '%s\n' "$recipe" | sed -n 's/.*- rustup@\(.*\)/\1/p' | tail -1)
cargo_ndk=$(printf '%s\n' "$recipe" | sed -n 's/.*cargo install cargo-ndk --version \([^ ]*\) .*/\1/p' | tail -1)
version=$(git show "$ref:rust/Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)

# Signing needs the host's apksigner: checked now, not after the build.
if [ -n "$keystore" ]; then
  [ -f "$keystore" ] || { echo "no keystore at $keystore"; exit 1; }
  sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
  bt=$(ls -d "$sdk"/build-tools/* 2>/dev/null | sort -V | tail -1)
  [ -x "$bt/apksigner" ] || { echo "no apksigner under $sdk/build-tools (set ANDROID_HOME)"; exit 1; }
fi

# A killed run can leave root-owned files: remove them from inside a container.
if [ -e "$out" ] && ! rm -rf "$out" 2>/dev/null; then
  docker run --rm --platform linux/amd64 -v "$out:/w" --entrypoint sh "$image" -c 'rm -rf /w/* /w/.[!.]*'
  rm -rf "$out"
fi
mkdir -p "$out"
echo "release build of $ref ($version) with NDK $ndk (log: build/release/build.log)"
docker run --rm --platform linux/amd64 \
  -v "$out:/out" -v "$repo:/podist-src:ro" -v podist-fdroid-cache:/root/.cache \
  -e NDK="$ndk" -e REF="$ref" -e RUSTUP="$rustup" -e CARGO_NDK="$cargo_ndk" -e OWNER="$(id -u):$(id -g)" \
  --entrypoint bash "$image" -c '
   trap "chown -R $OWNER /out" EXIT
   set -eu; . /etc/profile.d/bsenv.sh
   git config --global --add safe.directory "*"
   sdkmanager "ndk;$NDK" > /dev/null
   git clone -q /podist-src /work/podist && cd /work/podist
   # The exact commit, even one on no branch.
   git fetch -q /podist-src "$REF" && git checkout -q "$REF"
   # rustup at the recipe'"'"'s srclib tag, as F-Droid runs it.
   curl -sSf "https://raw.githubusercontent.com/rust-lang/rustup/$RUSTUP/rustup-init.sh" -o /tmp/rustup-init.sh
   sh /tmp/rustup-init.sh -y --default-toolchain none --profile minimal > /dev/null
   . "$HOME/.cargo/env"
   (cd rust && rustup toolchain install && cargo install cargo-ndk --version "$CARGO_NDK" --locked)
   cd android && ./gradlew --no-daemon :app:assembleRelease
   cp app/build/outputs/apk/release/app-release-unsigned.apk /out/' \
  > "$out/build.log" 2>&1 || { tail -40 "$out/build.log"; echo "release build FAILED"; exit 1; }
mv "$out/app-release-unsigned.apk" "$out/podist-$version-unsigned.apk"
if [ -n "$keystore" ]; then
  "$bt/apksigner" sign --ks "$keystore" --ks-key-alias "${PODIST_KEY_ALIAS:-podist}" \
    --out "$out/podist-$version.apk" "$out/podist-$version-unsigned.apk"
  "$bt/apksigner" verify "$out/podist-$version.apk"
fi
ls -la "$out"/*.apk
