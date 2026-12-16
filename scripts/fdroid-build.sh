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
ref=$(git rev-parse "${1:-HEAD}^{commit}") # a tag resolves to its commit
work=$repo/build/fdroid
# Pinned by digest so a run is repeatable; bump on purpose (was :master on 2026-12-08).
image=registry.gitlab.com/fdroid/docker-executable-fdroidserver@sha256:d436dd8460ed76dd8e459de4853929c3db8e1eedb0c231a039672011939abcc5

# The container runs as root; it hands its output back at the end (below). If an earlier
# run left root-owned files anyway, remove them from inside a container.
if [ -e "$work" ] && ! rm -rf "$work" 2>/dev/null; then
  docker run --rm --platform linux/amd64 -v "$work:/w" --entrypoint sh "$image" -c 'rm -rf /w/* /w/.[!.]*'
  rm -rf "$work"
fi
mkdir -p "$work/metadata" "$work/srclibs"
printf '{}\n' > "$work/config.yml"
chmod 600 "$work/config.yml"
printf 'RepoType: git\nRepo: https://github.com/rust-lang/rustup\n' > "$work/srclibs/rustup.yml"
# Same recipe, pointed at this checkout and commit instead of GitHub and a release tag.
sed -e "s|^Repo: .*|Repo: /podist-src|" -e "s|^    commit: .*|    commit: $ref|" \
  fdroid/io.github.podist.app.yml > "$work/metadata/io.github.podist.app.yml"

# The last Builds entry's (the recipe gains one per release).
ndk=$(awk '$1 == "ndk:" { v = $2 } END { print v }' fdroid/io.github.podist.app.yml)

echo "F-Droid build of $ref with NDK $ndk (log: build/fdroid/build.log)"
# Local mode only uses NDKs already installed, so install the recipe's NDK first.
# Downloads are cached in a Docker volume.
docker run --rm --platform linux/amd64 \
  -v "$work:/repo" -v "$repo:/podist-src:ro" -v podist-fdroid-cache:/root/.cache \
  -e NDK="$ndk" -e OWNER="$(id -u):$(id -g)" --entrypoint sh "$image" -c \
  'trap "chown -R $OWNER /repo" EXIT
   set -e; git config --global --add safe.directory "*"; . /etc/profile.d/bsenv.sh
   sdkmanager "ndk;$NDK"
   GRADLE_USER_HOME=${home_vagrant}/.gradle ${fdroidserver}/fdroid build --verbose --latest --no-tarball io.github.podist.app' \
  > "$work/build.log" 2>&1 || true
# fdroid exits 0 even when a build fails; the APK is the real signal.
if ! ls "$work"/unsigned/*.apk > /dev/null 2>&1; then
  tail -40 "$work/build.log"
  echo "F-Droid build FAILED"
  exit 1
fi
echo "$ref" > "$work/ref" # for scripts/verify-fdroid.sh
ls -la "$work"/unsigned/*.apk
