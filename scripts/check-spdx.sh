#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Every source file needs a GPL-3.0-or-later SPDX header in its first 3 lines (01, D17).
# The MIT audio crates live in tonearm (D102). Vendored upstream code is exempt.
set -eu
cd "$(dirname "$0")/.."
failures=$(git ls-files --cached --others --exclude-standard -- '*.rs' '*.kt' '*.kts' '*.sh' |
  while IFS= read -r f; do
    [ -f "$f" ] || continue   # tracked but deleted in the working tree
    case "$f" in
      (*/src/vendor/*) continue ;;   # upstream files kept byte-identical (D30)
      (*) want=GPL-3.0-or-later ;;
    esac
    if ! head -n 3 "$f" | grep -qx "\(//\|#\) SPDX-License-Identifier: $want"; then
      echo "$f: expected SPDX-License-Identifier: $want"
    fi
  done)
if [ -n "$failures" ]; then
  printf '%s\n' "$failures"
  exit 1
fi
