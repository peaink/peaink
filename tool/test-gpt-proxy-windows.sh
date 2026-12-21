#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2016 # rc, out and auth_sum are read inside the single-quoted strings check evals
# test-gpt-proxy-windows.sh -- proxy mode on Windows, black box: dictation.exe under Wine (tool/windows-under-wine.sh runs
# it after the conformance gate) against tool/lib/gpt-dictate-fake-server.ts's transcription proxy, in scratch folders.
#
#   bash tool/test-gpt-proxy-windows.sh <dictation.exe>
#
# Checks: `transcribe` with DICTATION_GPT_PROXY_URL and DICTATION_GPT_PROXY_KEY_FILE sends one upload to the proxy with
# the key file's key (trimmed) as its Bearer, and nothing to ChatGPT (no refresh, no account header), while the state
# folder's sign-in is one that cannot work (an expired non-JWT token with no refresh token, which outside proxy mode
# fails before anything is sent); `status` shows the proxy and never the key; a refused key is a plain error naming the
# proxy, one request, no refresh; a half-set pair is a configuration error that sends nothing; the same through the
# settings folder's config.toml ([gpt_proxy]). Windows has no mode bits: the key file's mode is not checked here.
set -euo pipefail
EXE="${1:?usage: test-gpt-proxy-windows.sh <dictation.exe>}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUN="$(command -v bun || echo "$HOME/.proto/shims/bun")"
PASS=0; FAIL=0
ok() { PASS=$((PASS + 1)); echo "  PASS  $1"; }
bad() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
check() { if eval "$1"; then ok "$2"; else bad "$2 [$1]"; fi; }

WORK="$(mktemp -d)"; SERVER_PID=""
cleanup() { if [ -n "$SERVER_PID" ]; then kill "$SERVER_PID" 2>/dev/null || true; fi; rm -rf "$WORK"; }
trap cleanup EXIT
. "$ROOT/tool/lib/fixture-wav.sh"
fixture_wav "$WORK/clip.wav" 1 0.1

: > "$WORK/requests.jsonl"
"$BUN" "$ROOT/tool/lib/gpt-dictate-fake-server.ts" refresh-ok "$WORK/requests.jsonl" > "$WORK/server.out" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 50); do grep -q '^NEW_ACCESS ' "$WORK/server.out" 2>/dev/null && break; sleep 0.1; done
PORT="$(awk '/^PORT /{print $2}' "$WORK/server.out")"
[ -n "$PORT" ] || { echo "fake server did not start: $(cat "$WORK/server.out")" >&2; exit 70; }

STATE="$WORK/state"; mkdir -p "$STATE/chatgpt"
printf '{"tokens": {"access_token": "not-a-jwt", "refresh_token": ""}}' > "$STATE/chatgpt/auth.json"
auth_sum="$(cksum < "$STATE/chatgpt/auth.json")"
printf '  proxy-key-0123456789abcdef\r\n' > "$WORK/proxy-key"
printf 'wrong\n' > "$WORK/wrong-key"
PURL="http://127.0.0.1:$PORT/proxy/transcribe"
run() { # URL KEYFILE ARGS... (either may be empty: unset)
  local u="$1" k="$2"; shift 2
  local e=(WINEDEBUG=-all DICTATION_STATE_DIR="$STATE" DICTATION_QUEUE_DIR="$WORK/queue" DICTATION_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" DICTATION_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token")
  [ -n "$u" ] && e+=(DICTATION_GPT_PROXY_URL="$u")
  [ -n "$k" ] && e+=(DICTATION_GPT_PROXY_KEY_FILE="$k")
  rc=0; out="$(env "${e[@]}" wine "$EXE" "$@" 2>"$WORK/stderr" | tr -d '\r')" || rc=$?
}
lines() { wc -l < "$WORK/requests.jsonl" | tr -d ' '; }

echo "=== proxy mode on Windows (dictation.exe under Wine) ==="
run "$PURL" "$WORK/proxy-key" transcribe "$WORK/clip.wav" --raw
check '[ "$rc" = 0 ] && [ "$(jq -r .text <<<"$out")" = "hello from the proxy" ]' "transcribe: the proxy's text, exit 0"
check '[ "$(lines)" = 1 ] && grep -q "\"path\":\"/proxy/transcribe\",\"bearerIsProxyKey\":true" "$WORK/requests.jsonl"' "one upload to the proxy, the key file's key (trimmed) as its Bearer"
check '! grep -q "chatgpt-account-id\|oauth/token\|backend-api" "$WORK/requests.jsonl"' "no account header, no refresh, nothing to ChatGPT"
check '[ "$auth_sum" = "$(cksum < "$STATE/chatgpt/auth.json")" ] && [ ! -e "$STATE/chatgpt/auth.json.lock" ]' "the sign-in untouched, its lock never taken"
run "$PURL" "$WORK/proxy-key" status
check '[ "$rc" = 0 ] && jq -e ".proxy.mode == \"on\" and .proxy.key_ok == true and .proxy.polish == \"off\"" >/dev/null <<<"$out"' "status: proxy on, key readable, polish off"
check '! grep -q "proxy-key-0123456789abcdef" <<<"$out$(cat "$WORK/stderr")"' "the key is never printed"
: > "$WORK/requests.jsonl"
run "$PURL" "$WORK/wrong-key" transcribe "$WORK/clip.wav" --raw
check '[ "$rc" = 1 ] && grep -q "transcription proxy $PURL answered HTTP 401" "$WORK/stderr" && [ "$(lines)" = 1 ]' "a refused key: a plain error naming the proxy, exit 1, one request, no refresh"
: > "$WORK/requests.jsonl"
run "$PURL" "" transcribe "$WORK/clip.wav" --raw
check '[ "$rc" = 1 ] && grep -q DICTATION_GPT_PROXY_KEY_FILE "$WORK/stderr" && [ "$(lines)" = 0 ]' "only the URL set: a configuration error, nothing sent (never ChatGPT)"
run "" "$WORK/proxy-key" transcribe "$WORK/clip.wav" --raw
check '[ "$rc" = 1 ] && grep -q DICTATION_GPT_PROXY_URL "$WORK/stderr" && [ "$(lines)" = 0 ]' "only the key file set: a configuration error, nothing sent"
cp "$WORK/proxy-key" "$STATE/proxy-key"
printf '[gpt_proxy]\nurl = "%s"\nkey_file = "proxy-key"\n' "$PURL" > "$STATE/config.toml"
run "" "" transcribe "$WORK/clip.wav" --raw
check '[ "$rc" = 0 ] && [ "$(jq -r .text <<<"$out")" = "hello from the proxy" ] && [ "$(lines)" = 1 ]' "config.toml [gpt_proxy] in the settings folder turns it on the same way"
check '[ "$auth_sum" = "$(cksum < "$STATE/chatgpt/auth.json")" ]' "the sign-in still untouched"

echo
echo "gpt-proxy-windows: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
