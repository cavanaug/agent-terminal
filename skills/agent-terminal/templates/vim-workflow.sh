#!/usr/bin/env bash
# Template: edit a file with vim, save it, and confirm vim exited cleanly.
#
# Usage: ./vim-workflow.sh FILE [CONTENT]
# Example: ./vim-workflow.sh /tmp/hello.txt "Hello, World!"
set -euo pipefail

FILE="${1:?usage: $0 FILE [CONTENT]}"
CONTENT="${2:-}"
S="vim-$$"

trap 'agent-terminal close "$S" >/dev/null 2>&1 || true' EXIT

# Everything after -- is the program; -u NONE keeps the user's vimrc out of it.
agent-terminal spawn --name "$S" -- vim -u NONE -N "$FILE" >/dev/null

# Ready when the file name shows in the message line.
agent-terminal wait -s "$S" "$(basename "$FILE")" -t 10000

if [ -n "$CONTENT" ]; then
  agent-terminal press -s "$S" i              # insert mode
  agent-terminal type -s "$S" "$CONTENT"     # literal text: no <…> or \ processing
  agent-terminal press -s "$S" Escape --settle 100
fi

# Save and quit, then wait for the process to end.
agent-terminal send -s "$S" ':wq<CR>'
agent-terminal wait -s "$S" --exit -t 5000

# The exit code is in the JSON envelope.
code="$(agent-terminal --json snapshot -s "$S" | jq -r '.data.exit_code')"
[ "$code" = "0" ] || { echo "vim exited with $code" >&2; exit 1; }

echo "Saved $FILE:"
cat "$FILE"
