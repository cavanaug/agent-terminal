#!/usr/bin/env bash
# Template: several sessions side by side — a shell, an editor, a monitor.
#
# Usage: ./multi-session.sh
set -euo pipefail

SH="shell-$$"
ED="editor-$$"
MON="monitor-$$"
FILE="$(mktemp /tmp/agent-terminal-demo.XXXXXX)"

cleanup() {
  for s in "$SH" "$ED" "$MON"; do
    agent-terminal close "$s" >/dev/null 2>&1 || true
  done
  rm -f "$FILE"
}
trap cleanup EXIT

echo "1. Start sessions (always name them when running more than one)"
agent-terminal spawn --name "$SH" --env PS1='$ ' -- bash --noprofile --norc -i >/dev/null
agent-terminal spawn --name "$ED" -- vi "$FILE" >/dev/null
agent-terminal spawn --name "$MON" --size 120x30 -- top >/dev/null

agent-terminal wait -s "$SH" '$ ' -t 5000
agent-terminal wait -s "$ED" '~' -t 5000
agent-terminal wait -s "$MON" --regex 'load average|Load Avg' -t 5000

agent-terminal ls

echo "2. Write a file in the editor"
agent-terminal send -s "$ED" 'i# Multi-session demo<CR>written by agent-terminal<Esc>'
agent-terminal send -s "$ED" ':w<CR>' --until-change --settle 100

echo "3. Read it back from the shell"
agent-terminal send -s "$SH" "cat $FILE<CR>" --until 'written by agent-terminal' --settle 100
agent-terminal snapshot -s "$SH" --format text --no-header --rows 0:4

echo "4. Glance at the monitor"
agent-terminal snapshot -s "$MON" --format text --no-header --rows 0:5

echo "5. Quit the programs and confirm they exited"
agent-terminal send -s "$ED" ':q<CR>'
agent-terminal press -s "$MON" q
agent-terminal wait -s "$ED" --exit -t 5000
agent-terminal wait -s "$MON" --exit -t 5000
agent-terminal ls                                  # both show exited(0)
