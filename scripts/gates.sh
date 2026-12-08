#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs every branch close-out gate (CLAUDE.md) and stops at the first failure. Each gate's
# own exit status decides; output goes to build/gates/<gate>.log and only a summary line is
# printed, so no pipe can hide a failure.
set -eu
cd "$(dirname "$0")/.."
root=$(pwd)
logs=$root/build/gates
mkdir -p "$logs"
[ -f .env ] && { set -a; . ./.env; set +a; }

gate() { # name, dir, command...
  name=$1; dir=$2; shift 2
  if (cd "$dir" && "$@") > "$logs/$name.log" 2>&1; then
    printf 'ok    %s\n' "$name"
  else
    printf 'FAIL  %s (see build/gates/%s.log)\n' "$name" "$name"
    tail -30 "$logs/$name.log"
    exit 1
  fi
}

gate spdx . ./scripts/check-spdx.sh
gate deps . ./scripts/check-deps.sh
gate vendored . ./scripts/check-vendored.sh
gate ndk . ./scripts/check-ndk.sh
gate fmt rust cargo fmt --all --check
gate clippy rust cargo clippy --workspace --all-targets --locked -- -D warnings
gate test rust cargo test --workspace --locked
gate deny rust cargo deny check
gate coverage rust cargo llvm-cov --workspace --locked
# Android-only code (the AAudio sink, the JNI shim) is only compiled, and so only linted, here.
for abi in arm64-v8a armeabi-v7a x86_64; do
  gate "android-clippy-$abi" rust cargo ndk -t "$abi" --platform 28 clippy --workspace --locked -- -D warnings
done
gate gradle android ./gradlew ktlintCheck lintDebug testDebugUnitTest

passed=$(grep -h '^test result' "$logs/test.log" | awk '{s += $4} END {print s}')
failed=$(grep -h '^test result' "$logs/test.log" | awk '{s += $6} END {print s}')
lines=$(grep '^TOTAL' "$logs/coverage.log" | awk '{print $10}')
echo "tests: $passed passed, $failed failed; line coverage: $lines"
cargo llvm-cov report --show-missing-lines --manifest-path rust/Cargo.toml 2>/dev/null | sed -n '/^Uncovered Lines:/,$p'
