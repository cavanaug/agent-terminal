#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SKILLS_DIR="$HOME/.agents/skills"

echo "Installing agent-terminal binary..."
cargo install --path "$SCRIPT_DIR/crates/agent-terminal-cli"

echo "Installing skills to $SKILLS_DIR/..."
mkdir -p "$SKILLS_DIR"
for skill in agent-terminal agent-terminal-nvim; do
    rm -rf "${SKILLS_DIR:?}/$skill"
    cp -r "$SCRIPT_DIR/skills/$skill" "$SKILLS_DIR/$skill"
done

echo "Done."
echo "  Binary:  $(command -v agent-terminal || echo "agent-terminal (not on PATH)")"
echo "  Skills:  $SKILLS_DIR/agent-terminal, $SKILLS_DIR/agent-terminal-nvim"
echo
echo "The same docs are built into the binary: run 'agent-terminal skill'"
echo "(or 'agent-terminal skill --list') if your agent can't read skill files."
