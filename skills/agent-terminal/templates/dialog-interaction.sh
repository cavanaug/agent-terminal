#!/usr/bin/env bash
# Template: drive dialog(1) boxes — yes/no, menu, checklist, input, message.
# Shows elements, observe flags, and exit codes for control flow.
#
# Usage: ./dialog-interaction.sh
# Requires: dialog, jq
set -euo pipefail

command -v dialog >/dev/null || { echo "dialog is not installed" >&2; exit 1; }

S="dialog-$$"
trap 'agent-terminal close "$S" >/dev/null 2>&1 || true' EXIT

# Start a fresh dialog in session $S (an exited session keeps its name until closed).
open_dialog() {
  agent-terminal close "$S" >/dev/null 2>&1 || true
  agent-terminal spawn --name "$S" -- dialog "$@" >/dev/null
}

echo "1. Yes/No"
open_dialog --yesno "Do you want to continue?" 10 40
agent-terminal wait -s "$S" 'continue' -t 5000
agent-terminal snapshot -s "$S" --format text --elements | grep '^# @e' || true
agent-terminal press -s "$S" Enter                       # default button: Yes
agent-terminal wait -s "$S" --exit -t 5000

echo "2. Menu"
open_dialog --menu "Choose an option:" 15 50 4 \
  1 "Option One" 2 "Option Two" 3 "Option Three" 4 "Exit"
agent-terminal wait -s "$S" 'Choose' -t 5000
agent-terminal press -s "$S" Down --repeat 2 --until-change --settle 100
agent-terminal press -s "$S" Enter
agent-terminal wait -s "$S" --exit -t 5000

echo "3. Checklist"
open_dialog --checklist "Select items:" 15 50 4 \
  1 "Item A" off 2 "Item B" off 3 "Item C" off 4 "Item D" off
agent-terminal wait -s "$S" 'Select' -t 5000
toggles() {
  agent-terminal snapshot -s "$S" --format json --elements \
    | jq -r '.elements[] | select(.kind == "toggle") | "  \(.text) row \(.row) checked=\(.checked)"'
}
toggles
agent-terminal press -s "$S" Space --until-change        # Item A
agent-terminal press -s "$S" Down --repeat 2
agent-terminal press -s "$S" Space --until-change --settle 100   # Item C
toggles
agent-terminal press -s "$S" Enter
agent-terminal wait -s "$S" --exit -t 5000

echo "4. Input"
open_dialog --inputbox "Enter your name:" 10 40
agent-terminal wait -s "$S" 'name' -t 5000
agent-terminal type -s "$S" 'Agent Smith' --until 'Agent Smith'
agent-terminal press -s "$S" Enter
agent-terminal wait -s "$S" --exit -t 5000

echo "5. Message box: click OK if the program has mouse support, else press Enter"
open_dialog --msgbox "Demo complete!" 10 40
agent-terminal wait -s "$S" 'complete' -t 5000
rc=0
agent-terminal click -s "$S" --text 'OK' || rc=$?
case "$rc" in
  0) ;;
  7) agent-terminal press -s "$S" Enter ;;               # MOUSE_NOT_ENABLED
  *) exit "$rc" ;;
esac
agent-terminal wait -s "$S" --exit -t 5000

echo "Done."
