#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Enforces the 01 crate table: only podist-ffi and podist-cli may depend on podist-core,
# and nothing may depend on podist-ffi or podist-cli. Covers every dependency kind on every
# target. The MIT audio crates are in tonearm now (D102), which keeps GPL code out on its own.
set -eu
cd "$(dirname "$0")/../rust"
status=0

check() { # crate, allowed dependents (space-separated)
  # Fails loudly if the crate doesn't exist, so a rename can't make this pass vacuously.
  if ! tree=$(cargo tree --workspace --locked --target all -e normal,build,dev \
      -i "$1" --depth 1 --prefix none); then
    echo "cargo tree failed for $1"; exit 1
  fi
  for d in $(printf '%s\n' "$tree" | tail -n +2 | awk '{print $1}' | sort -u); do
    case " $2 " in
      *" $d "*) ;;
      *) echo "$d must not depend on $1"; status=1 ;;
    esac
  done
}

check podist-core "podist-ffi podist-cli"
check podist-ffi ""
check podist-cli ""
exit $status
