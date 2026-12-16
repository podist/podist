#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Checks our signed release against F-Droid's build of the same commit the way F-Droid does
# for reproducible builds (D82): fdroidserver's verify_apks copies our signature onto its
# unsigned APK and verifies it. Usage: scripts/verify-fdroid.sh <our signed APK>
# [F-Droid's unsigned APK, default: the one scripts/fdroid-build.sh left in build/fdroid/].
set -eu
# Before the cd below: relative paths mean where the command was run.
abs() { (cd "$(dirname "$1")" && echo "$(pwd)/$(basename "$1")"); }
signed=$(abs "$1")
unsigned=${2:+$(abs "$2")}
cd "$(dirname "$0")/.."
if [ -z "$unsigned" ]; then
  for f in build/fdroid/unsigned/*.apk; do [ -f "$f" ] && unsigned=$(pwd)/$f; done
  [ -n "$unsigned" ] || { echo "no F-Droid build in build/fdroid/unsigned (run scripts/fdroid-build.sh)"; exit 1; }
  [ -f build/fdroid/ref ] && echo "F-Droid's build is of $(cat build/fdroid/ref)"
fi
image=$(awk -F= '$1 == "image" { print $2 }' scripts/fdroid-build.sh)
work=$(pwd)/build/verify
if [ -e "$work" ] && ! rm -rf "$work" 2>/dev/null; then
  docker run --rm --platform linux/amd64 -v "$work:/w" --entrypoint sh "$image" -c 'rm -rf /w/* /w/.[!.]*'
  rm -rf "$work"
fi
mkdir -p "$work/tmp"
cp "$signed" "$work/signed.apk"
cp "$unsigned" "$work/unsigned.apk"
docker run --rm --platform linux/amd64 -v "$work:/v" -e OWNER="$(id -u):$(id -g)" \
  --entrypoint bash "$image" -c '
   trap "chown -R $OWNER /v" EXIT
   set -eu; . /etc/profile.d/bsenv.sh; cd "$fdroidserver"
   python3 -c "
import sys
import fdroidserver.common as c
c.config = c.read_config()  # its defaults: where apksigner is
error = c.verify_apks(\"/v/signed.apk\", \"/v/unsigned.apk\", \"/v/tmp\")
print(\"MATCH: F-Droid would accept our signature on its build\" if error is None else \"NO MATCH: \" + error)
sys.exit(error is not None)
"'
