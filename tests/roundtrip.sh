#!/usr/bin/env bash
# Round-trip ANSI fidelity test.
#
# Proves that agent-terminal's ANSI snapshot output is faithful: a terminal
# emulator can parse it back into the same screen (text, styles, colours).
#
# Pipeline:
#   1. Spawn session A displaying a styled ANSI fixture
#   2. Capture A as JSON (schema 1: rows[].t + rows[].spans) and as ANSI
#      (`snapshot --format ansi --no-header`)
#   3. Spawn session B that replays A's ANSI output
#   4. Capture B as JSON
#   5. Compare rows (text and style spans) between A and B
#
# Runs against an isolated runtime dir and daemon instance.
# Requirements: bash, jq, perl, and cargo (unless AGENT_TERMINAL_BIN names a
# prebuilt binary, e.g. AGENT_TERMINAL_BIN=target/release/agent-terminal).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
FIXTURE="$SCRIPT_DIR/fixtures/roundtrip.ansi"
BIN="${AGENT_TERMINAL_BIN:-${CARGO_TARGET_DIR:-$PROJECT_DIR/target}/debug/agent-terminal}"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/agent-terminal-roundtrip.XXXXXX")"
WORK_DIR="$TMP_ROOT/work"
HOME_DIR="$TMP_ROOT/home"
RUN_DIR="$TMP_ROOT/run"
INSTANCE="roundtrip-$$"
SRC_SESSION="roundtrip-src"
DST_SESSION="roundtrip-dst"
mkdir -p "$WORK_DIR" "$HOME_DIR"
mkdir -m 0700 "$RUN_DIR"

phase() {
    printf '\n==> %s\n' "$1"
}

die() {
    echo "FAIL: $1" >&2
    exit 1
}

run_agent() {
    env -u AGENT_TERMINAL_SESSION \
        -u AGENT_TERMINAL_JSON \
        AGENT_TERMINAL_INSTANCE="$INSTANCE" \
        AGENT_TERMINAL_SOCKET_DIR="$RUN_DIR" \
        HOME="$HOME_DIR" \
        XDG_STATE_HOME="$HOME_DIR/.local/state" \
        "$BIN" "$@"
}

validate_snapshot() {
    local path="$1"
    local label="$2"

    jq -e '.schema == 1 and (.rows | type == "array") and (.hash | test("^[0-9a-f]{16}$"))' \
        "$path" > /dev/null || die "$label is not a schema-1 JSON snapshot"
}

# Rows as comparable JSON: text (trailing whitespace trimmed) and spans.
normalized_rows() {
    jq -S '[.rows[] | {r, t: (.t | sub("\\s+$"; "")), spans: (.spans // [])}]
           | map(select(.t != "" or (.spans | length) > 0))' "$1"
}

cleanup() {
    local exit_code=$?
    trap - EXIT

    run_agent close "$SRC_SESSION" >/dev/null 2>&1 || true
    run_agent close "$DST_SESSION" >/dev/null 2>&1 || true
    run_agent stop >/dev/null 2>&1 || true

    if [ "$exit_code" -eq 0 ]; then
        rm -rf "$TMP_ROOT"
    else
        echo "Preserving failed round-trip temp dir: $TMP_ROOT" >&2
    fi

    exit "$exit_code"
}
trap cleanup EXIT

if [ -z "${AGENT_TERMINAL_BIN:-}" ]; then
    phase "Build debug binary"
    (cd "$PROJECT_DIR" && cargo build) || die "cargo build failed"
fi
[ -x "$BIN" ] || die "Missing binary: $BIN"
echo "Binary: $BIN ($("$BIN" --version))"

phase "Check tracked ANSI fixture"
[ -f "$FIXTURE" ] || die "Missing fixture: $FIXTURE"

phase "Spawn source session"
name="$(run_agent spawn --name "$SRC_SESSION" -- bash -c "cat '$FIXTURE'; sleep 60")"
[ "$name" = "$SRC_SESSION" ] || die "spawn printed '$name', expected '$SRC_SESSION'"
run_agent wait -s "$SRC_SESSION" -t 5000 'Bold text' \
    || die "Source wait did not observe rendered fixture text"
run_agent wait -s "$SRC_SESSION" --stable 200 -t 5000 \
    || die "Source screen did not settle"

phase "Capture source snapshots"
run_agent snapshot -s "$SRC_SESSION" --format json > "$WORK_DIR/A.json" \
    || die "Failed to capture JSON snapshot A"
run_agent snapshot -s "$SRC_SESSION" --format ansi --no-header > "$WORK_DIR/A.ansi" \
    || die "Failed to capture ANSI snapshot A"

validate_snapshot "$WORK_DIR/A.json" "Source snapshot"
[ -s "$WORK_DIR/A.ansi" ] || die "Source ANSI snapshot was empty"
jq -e '[.rows[] | select(.spans)] | length > 0' "$WORK_DIR/A.json" > /dev/null \
    || die "Source snapshot has no style spans"

phase "Prepare ANSI replay"
# Drop the final newline so replaying the last row does not scroll.
cp "$WORK_DIR/A.ansi" "$WORK_DIR/replay.ansi"
perl -pi -e 'chomp if eof' "$WORK_DIR/replay.ansi"
echo "Replay: $(wc -l < "$WORK_DIR/A.ansi") lines"

phase "Spawn destination session"
name="$(run_agent spawn --name "$DST_SESSION" -- bash -c "cat '$WORK_DIR/replay.ansi'; sleep 60")"
[ "$name" = "$DST_SESSION" ] || die "spawn printed '$name', expected '$DST_SESSION'"
run_agent wait -s "$DST_SESSION" -t 5000 'Bold text' \
    || die "Destination wait did not observe replayed text"
run_agent wait -s "$DST_SESSION" --stable 200 -t 5000 \
    || die "Destination screen did not settle"

phase "Capture destination snapshot"
run_agent snapshot -s "$DST_SESSION" --format json > "$WORK_DIR/B.json" \
    || die "Failed to capture JSON snapshot B"
validate_snapshot "$WORK_DIR/B.json" "Destination snapshot"

phase "Compare round-trip state"
normalized_rows "$WORK_DIR/A.json" > "$WORK_DIR/rows-A.json"
normalized_rows "$WORK_DIR/B.json" > "$WORK_DIR/rows-B.json"

jq -r '.[] | .t' "$WORK_DIR/rows-A.json" > "$WORK_DIR/text-A.txt"
jq -r '.[] | .t' "$WORK_DIR/rows-B.json" > "$WORK_DIR/text-B.txt"
jq -S '[.[] | {r, spans}]' "$WORK_DIR/rows-A.json" > "$WORK_DIR/spans-A.json"
jq -S '[.[] | {r, spans}]' "$WORK_DIR/rows-B.json" > "$WORK_DIR/spans-B.json"

PASS=true

if ! diff -u "$WORK_DIR/text-A.txt" "$WORK_DIR/text-B.txt" > "$WORK_DIR/text-diff.txt" 2>&1; then
    echo "TEXT MISMATCH:"
    cat "$WORK_DIR/text-diff.txt"
    PASS=false
else
    echo "  Row text: MATCH ($(wc -l < "$WORK_DIR/text-A.txt") rows)"
fi

if ! diff -u "$WORK_DIR/spans-A.json" "$WORK_DIR/spans-B.json" > "$WORK_DIR/spans-diff.txt" 2>&1; then
    echo "STYLE SPAN MISMATCH:"
    cat "$WORK_DIR/spans-diff.txt"
    PASS=false
else
    SPAN_COUNT=$(jq '[.[].spans[]] | length' "$WORK_DIR/spans-A.json")
    echo "  Style spans: MATCH ($SPAN_COUNT spans)"
fi

if $PASS; then
    echo ""
    echo "PASS: Round-trip ANSI fidelity verified."
    exit 0
else
    echo ""
    echo "FAIL: Round-trip mismatch detected."
    exit 1
fi
