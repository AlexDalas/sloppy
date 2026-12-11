#!/usr/bin/env bash
# Fails if any .slint file other than ui/theme.slint contains a colour literal
# (#rgb, #rrggbb, #rrggbbaa) or a non-zero size literal (px, phx, pt, rem).
# All visual values must come from the Theme global (see PLAN.md, Theming).
set -euo pipefail
cd "$(dirname "$0")/.."

files=$(find crates -name '*.slint' -not -path '*/ui/theme.slint')
[ -z "$files" ] && exit 0

# Strip // comments before checking.
bad=0
for f in $files; do
  hits=$(sed 's://.*$::' "$f" | grep -nE '#[0-9a-fA-F]{3,8}\b|\b([1-9][0-9]*(\.[0-9]+)?|0\.[0-9]*[1-9][0-9]*)(px|phx|pt|rem)\b' || true)
  if [ -n "$hits" ]; then
    echo "$f: colour or size literal outside theme.slint:"
    echo "$hits" | sed 's/^/  /'
    bad=1
  fi
done
if [ "$bad" -ne 0 ]; then
  echo "Move these values into crates/ui/ui/theme.slint as Theme tokens."
  exit 1
fi
echo "Theme literal check passed."
