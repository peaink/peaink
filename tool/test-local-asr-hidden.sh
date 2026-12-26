#!/usr/bin/env bash
# test-local-asr-hidden.sh -- the local speech engine is in no public build (stage 1 of the owner's 2026-12-25
# approval: built and proved, offered to nobody; crates/local-asr/README.md § The gate). Against
# the binary the gate ships (tool/lib/inkwire-bin.sh: the default features, as the release builds it):
#
#   1. none of the engine is compiled in: not its command, its download host, its helper's name or its setting's
#      words appear anywhere in the binary's bytes, so it can neither show the engine nor download anything;
#   2. a person's config.toml that chooses it is an unknown key to `dictation config check` (the setting does nothing);
#   3. (stage 2) the release's plan for the helper is off, and every release step that builds, pins or uploads it, or
#      builds an app with the feature, waits for that plan (release/workflow.test.ts).
#
# Optional, when a second binary is given (BIN_WITH, the same build with --features local-asr): the same probes find
# all of it there, so the first part cannot pass by looking for the wrong words.
#
#   bash tool/test-local-asr-hidden.sh            (BIN_WITH=path for the positive control)
# Hermetic: yes (reads the binary; config check runs in scratch folders).
# shellcheck disable=SC2016 # check() evaluates its condition later, so the single quotes are meant
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
PASS=0; FAIL=0
check() {  # condition description
  if eval "$1"; then PASS=$((PASS + 1)); echo "  PASS  $2"; else FAIL=$((FAIL + 1)); echo "  FAIL  $2"; fi
}
# The words only the engine's code holds: its command, its pinned download host, the helper's name, the setting's
# key, a sentence of its own, and (stage 2) its screen's heading and buttons, the helper's pin file and the words of
# the helper's update, so neither the screens nor the helper download can reach a public build.
WORDS=("local-engine" "huggingface.co" "dictation-local-asr" "local_model" "The local speech engine"
  "Turn speech into text on this computer" "speech on this computer" "Use for dictation" "Update the helper"
  "local-asr-helper.pin" "releases/download" "engine's helper" "Speech on this computer" "engine-window")
has() { LC_ALL=C grep -a -c -F -- "$2" "$1" || true; }

echo "=== the public build ($BIN) holds none of the engine ==="
for w in "${WORDS[@]}"; do
  n="$(has "$BIN" "$w")"
  check '[ "$n" = 0 ]' "\"$w\" is not in the binary (found $n)"
done

echo "=== a config.toml that chooses the engine is an unknown key there ==="
mkdir -p "$W/cfg"
printf '[engine]\nspeech = "local"\nlocal_model = "qwen3-asr-0.6b"\n' > "$W/cfg/config.toml"
out="$(DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state" "$BIN" config check 2>&1 || true)"
check 'grep -q "engine" <<<"$out" && grep -qi "unknown" <<<"$out"' "config check calls [engine] unknown: $(grep -i "engine" <<<"$out" | head -1)"

if [ -n "${BIN_WITH:-}" ]; then
  echo "=== the positive control ($BIN_WITH, built with --features local-asr) holds all of it ==="
  for w in "${WORDS[@]}"; do
    n="$(has "$BIN_WITH" "$w")"
    check '[ "$n" -gt 0 ]' "\"$w\" is in the control ($n)"
  done
  out="$(DICTATION_CONFIG_DIR="$W/cfg" DICTATION_STATE_DIR="$W/state2" "$BIN_WITH" config check 2>&1 || true)"
  check '! grep -qi "unknown.*engine\|engine.*unknown" <<<"$out"' "config check knows [engine] in the control"

  echo "=== the terminal route in the control (stage 2: every step of the window as plain sentences) ==="
  le() { DICTATION_CONFIG_DIR="$W/cfg3" DICTATION_STATE_DIR="$W/state3" "$BIN_WITH" local-engine "$@"; }
  mkdir -p "$W/cfg3"
  rc=0; out="$(le help 2>&1)" || rc=$?
  check '[ "$rc" = 0 ] && grep -q "download qwen3-asr-0.6b" <<<"$out" && grep -q "Ctrl-C cancels" <<<"$out" && grep -q "stop-using" <<<"$out"' "help walks through every step (rc $rc)"
  rc=0; out="$(le list 2>&1)" || rc=$?
  check '[ "$rc" = 0 ] && grep -q "^Qwen3-ASR 0.6B" <<<"$out" && grep -q "^Qwen3-ASR 1.7B" <<<"$out"' "list names both sizes with their download and memory (rc $rc)"
  rc=0; out="$(le status 2>&1)" || rc=$?
  check '[ "$rc" = 0 ] && grep -q "^In use for dictation: no" <<<"$out" && grep -q "^Processor: " <<<"$out"' "status says what is in use, the helper and this computer (rc $rc)"
  rc=0; out="$(le use qwen3-asr-0.6b 2>&1)" || rc=$?
  check '[ "$rc" = 66 ] && grep -q "is not downloaded yet" <<<"$out"' "use before a download is refused with a sentence (rc $rc)"
  rc=0; out="$(le remove qwen3-asr-0.6b 2>&1)" || rc=$?
  check '[ "$rc" = 0 ] && grep -q "was not downloaded" <<<"$out"' "remove of nothing says so (rc $rc)"
  rc=0; out="$(le stop-using 2>&1)" || rc=$?
  check '[ "$rc" = 0 ] && grep -q "does not use the engine" <<<"$out"' "stop-using when not in use says so (rc $rc)"
  rc=0; out="$(le download whisper 2>&1)" || rc=$?
  check '[ "$rc" = 64 ] && grep -q "choose one of" <<<"$out"' "an unknown size is refused with the choices (rc $rc)"
  check '[ ! -e "$W/cfg3/config.toml" ]' "none of it wrote config.toml"
fi

# 3. The release (stage 2): its plan for the engine's helper is off with the real channels.toml, so no release
# builds, pins or uploads a helper or builds an app with the feature; the workflow's own test proves every such
# step waits for that plan.
echo "=== the release leaves the engine out (packaging/channels.toml [local_asr] offer) ==="
rc=0; plan="$(cd "$ROOT" && bun release/channels.ts local-asr-plan 2>/dev/null)" || rc=$?
check '[ "$rc" = 0 ] && [ "$plan" = off ]' "the release's plan for the helper is off (got '$plan', rc $rc)"
rc=0; out="$(cd "$ROOT" && bun test release/workflow.test.ts -t "local speech engine" 2>&1)" || rc=$?
check '[ "$rc" = 0 ] && grep -q " 0 fail" <<<"$out"' "every helper step in the release workflow waits for the plan (rc $rc)"

echo "test-local-asr-hidden: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
