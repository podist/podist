#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Fails if a source file lacks an SPDX header in its first 3 lines, or if an MIT audio
# crate contains a GPL header (01, D20).
set -eu
cd "$(dirname "$0")/.."
status=0
for f in $(git ls-files --cached --others --exclude-standard -- '*.rs' '*.kt' '*.kts' '*.sh'); do
  if ! head -n 3 "$f" | grep -q 'SPDX-License-Identifier: '; then
    echo "missing SPDX header: $f"; status=1
  fi
  case "$f" in
    rust/crates/audio-*)
      if head -n 3 "$f" | grep -q 'SPDX-License-Identifier: GPL'; then
        echo "GPL header in MIT crate: $f"; status=1
      fi ;;
  esac
done
exit $status
