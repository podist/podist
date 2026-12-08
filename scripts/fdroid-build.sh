#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Builds podist the way F-Droid does (fdroidserver in Docker), from a commit in this repo,
# using the recipe in fdroid/io.github.podist.app.yml. Usage: scripts/fdroid-build.sh [ref]
# Output and logs: build/fdroid/. Needs Docker; the image is amd64-only (emulated on arm64).
# Runs fdroid in local mode (it fetches srclibs itself); the image already has what the
# recipe's sudo: step installs on F-Droid's build server (gcc, JDK 21).
set -eu
cd "$(dirname "$0")/.."
repo=$(pwd)
ref=$(git rev-parse "${1:-HEAD}")
work=$repo/build/fdroid
image=registry.gitlab.com/fdroid/docker-executable-fdroidserver:master

rm -rf "$work"
mkdir -p "$work/metadata" "$work/srclibs"
printf '{}\n' > "$work/config.yml"
chmod 600 "$work/config.yml"
printf 'RepoType: git\nRepo: https://github.com/rust-lang/rustup\n' > "$work/srclibs/rustup.yml"
# Same recipe, pointed at this checkout and commit instead of GitHub and a release tag.
sed -e "s|^Repo: .*|Repo: /podist-src|" -e "s|^    commit: .*|    commit: $ref|" \
  fdroid/io.github.podist.app.yml > "$work/metadata/io.github.podist.app.yml"

ndk=$(awk '$1 == "ndk:" { print $2 }' fdroid/io.github.podist.app.yml)

echo "F-Droid build of $ref with NDK $ndk (log: build/fdroid/build.log)"
# Local mode only uses NDKs already installed, so install the recipe's NDK first.
# Downloads are cached in a Docker volume.
docker run --rm --platform linux/amd64 \
  -v "$work:/repo" -v "$repo:/podist-src:ro" -v podist-fdroid-cache:/root/.cache \
  -e NDK="$ndk" --entrypoint sh "$image" -c \
  'set -e; git config --global --add safe.directory "*"; . /etc/profile.d/bsenv.sh
   sdkmanager "ndk;$NDK"
   GRADLE_USER_HOME=${home_vagrant}/.gradle ${fdroidserver}/fdroid build --verbose --latest --no-tarball io.github.podist.app' \
  > "$work/build.log" 2>&1 || true
# fdroid exits 0 even when a build fails; the APK is the real signal.
if ! ls "$work"/unsigned/*.apk > /dev/null 2>&1; then
  tail -40 "$work/build.log"
  echo "F-Droid build FAILED"
  exit 1
fi
ls -la "$work"/unsigned/*.apk
