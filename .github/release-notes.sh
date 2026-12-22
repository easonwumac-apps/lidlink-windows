#!/usr/bin/env bash
# Prints the text of a release page: the version's part of CHANGELOG.md, then how to install it.
# Usage: release-notes.sh <version> [<sha256 of Lidlink-Setup.exe>]
set -euo pipefail
version=$1
sha256=${2:-}
cd "$(dirname "$0")/.."
repo=https://github.com/easonwumac-apps/lidlink-windows

notes=$(awk -v v="$version" '{sub(/\r$/, "")} /^## /{on = ($2 == v); next} on' CHANGELOG.md | sed '/./,$!d')
if [ -z "$notes" ]; then
  echo "CHANGELOG.md says nothing about $version" >&2
  exit 1
fi
before=$(awk -v v="$version" '/^## /{if (found) {print $2; exit} found = ($2 == v)}' CHANGELOG.md)

printf '%s\n' "$notes"
cat <<'EOF'

---

### Install or update / 安裝或更新

Download `Lidlink-Setup.exe` below and run it. Over an older version, your paired phones stay. If Windows says "Windows protected your PC", click **More info**, then **Run anyway**: the app is not signed yet.

下載下方的 `Lidlink-Setup.exe` 並執行。直接蓋過舊版即可，已配對的手機會保留。如果出現「Windows 已保護您的電腦」，按 **其他資訊**，再按 **仍要執行**，這是因為程式還沒有數位簽章。
EOF
if [ -n "$sha256" ]; then printf '\nSHA-256: `%s`\n' "$sha256"; fi
if [ -n "$before" ]; then printf '\n[All code changes since %s](%s/compare/v%s...v%s)\n' "$before" "$repo" "$before" "$version"; fi
