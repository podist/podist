<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Selawik (vendored font)

The app's typeface (06, D62): Microsoft's Selawik 1.01, an open-source fallback for Segoe UI,
under the SIL Open Font License 1.1 (`LICENSE.txt`, Reserved Font Name "Selawik").

- Source: https://github.com/microsoft/Selawik, release `1.01`, `Selawik_Release.zip`
  (SHA-256 `3f62c51e05e3b5a1e6241cf92a371f0be2ea1183aa87b30718bbd40832a8d423`).
- Used, unmodified: `selawkl.ttf` (Light) as `res/font/selawik_light.ttf` and `selawk.ttf`
  (Regular) as `res/font/selawik_regular.ttf`. Renamed files only: Android resource names
  must be lowercase. The OFL allows that; the fonts themselves are byte-identical.
- `scripts/check-vendored.sh` checks them against `SHA256SUMS`.
- To update: download the new release, copy the two files over, update `VERSION` and
  `SHA256SUMS` (`shasum -a 256` of the upstream files), and the zip's hash above.
