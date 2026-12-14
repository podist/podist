#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Vendored code (D30) must stay byte-identical to upstream and match the version that
# rust/Cargo.lock uses, since the Rust and Kotlin halves call each other by name.
set -eu
cd "$(dirname "$0")/.."
dir=android/bindings/src/vendor/rustls-platform-verifier
want=$(cat "$dir/VERSION")
# Each [[package]] block lists name, then version.
have=$(awk '$0 == "name = \"rustls-platform-verifier\"" { getline; gsub(/version = |"/, ""); print }' rust/Cargo.lock)
if [ "$(printf '%s\n' "$have" | grep -c .)" -gt 1 ]; then
  echo "Cargo.lock has several rustls-platform-verifier versions ($(echo $have)); the Kotlin side can match only one"
  exit 1
fi
if [ "$want" != "$have" ]; then
  echo "vendored rustls-platform-verifier is $want but Cargo.lock has ${have:-nothing}; see $dir/README.md"
  exit 1
fi
if ! (cd "$dir" && shasum -a 256 -c --quiet SHA256SUMS); then
  echo "vendored files in $dir differ from upstream $want"
  exit 1
fi

# The Selawik font (D62): byte-identical to the upstream release recorded there.
fonts=android/app/third_party/selawik
if ! (cd "$fonts" && shasum -a 256 -c --quiet SHA256SUMS); then
  echo "the Selawik fonts differ from upstream $(cat "$fonts/VERSION"); see $fonts/README.md"
  exit 1
fi
