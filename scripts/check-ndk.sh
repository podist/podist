#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The NDK version is pinned in three places; they must agree (01).
set -eu
cd "$(dirname "$0")/.."
gradle=$(sed -n 's/^ *ndkVersion = "\(.*\)"/\1/p' android/bindings/build.gradle.kts)
ci=$(sed -n 's/^ *NDK_VERSION: "\([^"]*\)".*/\1/p' .github/workflows/ci.yml)
fdroid=$(awk '$1 == "ndk:" { print $2 }' fdroid/io.github.podist.app.yml)
if [ -z "$gradle" ] || [ "$gradle" != "$ci" ] || [ "$gradle" != "$fdroid" ]; then
  echo "NDK versions differ: gradle=${gradle:-?} ci=${ci:-?} fdroid=${fdroid:-?}"
  exit 1
fi
