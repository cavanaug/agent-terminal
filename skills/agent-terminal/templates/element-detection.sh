#!/usr/bin/env bash
# Template: element detection — read toggles/buttons, act, verify the change,
# and click an element by ref (falling back to keys without mouse support).
#
# Usage: ./element-detection.sh
# Requires: dialog, jq
set -euo pipefail

S="elements-$$"
trap 'agent-terminal close "$S" >/dev/null 2>&1 || true' EXIT

agent-terminal spawn --name "$S" -- dialog --checklist "Select features to enable:" 15 60 5 \
  notifications "Push notifications" on \
  darkmode "Dark mode theme" off \
  autosave "Auto-save documents" on \
  analytics "Usage analytics" off \
  updates "Auto-updates" on >/dev/null
agent-terminal wait -s "$S" 'Select features' -t 5000

echo "== Elements (text form) =="
agent-terminal snapshot -s "$S" --format text --elements | grep '^# @e' || true

echo "== Toggles (JSON) =="
SNAP="$(agent-terminal snapshot -s "$S" --format json --elements)"
echo "$SNAP" | jq -r '.elements[] | select(.kind == "toggle") | "  @\(.ref) \(.text) row \(.row) checked=\(.checked)"'
echo "  checked: $(echo "$SNAP" | jq '[.elements[] | select(.checked == true)] | length')"

echo "== Toggle 'darkmode' (second item) =="
# The last snapshot is the diff baseline.
agent-terminal press -s "$S" Down
agent-terminal press -s "$S" Space --until-change --settle 100
agent-terminal diff -s "$S"

echo "== Confirm with the OK button =="
# Refs are per snapshot: take a fresh one right before clicking.
REF="$(agent-terminal snapshot -s "$S" --format json --elements \
  | jq -r 'first(.elements[] | select(.kind == "button" and (.text | test("OK")))) | .ref')"
rc=0
if [ -n "$REF" ] && [ "$REF" != "null" ]; then
  agent-terminal click -s "$S" "@$REF" || rc=$?
else
  rc=3
fi
case "$rc" in
  0) ;;
  3|7) agent-terminal press -s "$S" Enter ;;   # no such element / MOUSE_NOT_ENABLED: use keys
  *) exit "$rc" ;;
esac

agent-terminal wait -s "$S" --exit -t 5000
echo "dialog exited"
