#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

echo "Installing agent-terminal binary..."
cargo install --path "$SCRIPT_DIR/crates/agent-terminal-cli"

echo "Installing agent-terminal skill to ~/.agents/skills/..."
mkdir -p "$HOME/.agents/skills"
cp -r "$SCRIPT_DIR/skills/agent-terminal" "$HOME/.agents/skills/agent-terminal"

echo "Done."
echo "  Binary:  $(which agent-terminal)"
echo "  Skill:   $HOME/.agents/skills/agent-terminal"
