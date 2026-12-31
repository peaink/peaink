#!/usr/bin/env bash
# test-gpt-dictate -- the left-⌥⌥ ChatGPT dictation, through the shipped binary
# (ChatGPTDictation.swift). Hermetic: a local fake stands in for OpenAI.
#
# WHAT IS UNDER TEST (2026-11-20)
#   - The double-tap state machine (--probe-option-double-tap): two clean taps of
#     Left Option fire on the second release; a long hold, a long gap, a key or
#     another modifier between, or a dirty press do not; a third tap starts over.
#   - `dictation gpt-dictate transcribe FILE` against the fake
#     (tool/lib/gpt-dictate-fake-server.ts):
#       * a token close to expiry is refreshed first with Codex's own request
#         (JSON grant_type=refresh_token, Codex's client id, the stored refresh
#         token), the new tokens are written back atomically (mode 0600, every
#         other field kept, last_refresh stamped) and the upload uses them;
#       * a fresh token the service refuses (401) is refreshed once and retried;
#       * a refused refresh (invalid_grant) exits 2 (sign in again) and leaves
#         auth.json untouched;
#       * an empty transcript exits 3; no sign-in exits 2; bad usage exits 64.
#   - `dictation gpt-dictate status` prints JSON and never a token.
#   - The upload body is streamed from the recording (StreamedUpload.swift): nothing is staged in
#     TMPDIR while it uploads, the request has a Content-Length (not chunked), and the server gets
#     the recording's exact bytes (SHA-256).
# Run: bash tool/test-gpt-dictate.sh   (needs bun)
# shellcheck disable=SC2016,SC2034  # check() evals its condition later: it stays unexpanded, and the variables it reads look unused
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1
command -v bun >/dev/null || { echo "bun not found" >&2; exit 1; }

PASS=0; FAIL=0
ok()   { PASS=$((PASS+1)); printf '  PASS  %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf '  FAIL  %s\n' "$1"; }
check() { if eval "$1"; then ok "$2"; else bad "$2 [$1]"; fi; }
# The long cases (a 25-minute recording chunked and joined, its Ogg chunks, a 23-minute streamed upload: about 20 s
# of the suite's 40) are the release tier's (owner, 2026-11-29, P3 of
# 2026-11-29). DICTATION_TEST_LONG: 1 (default, by hand) runs
# everything; 0 (moon's inkwire:test-gpt-dictate, the smoke tier) all but the long cases; only (moon's
# inkwire:test-gpt-dictate-long, in check) the long cases alone.
LONG="${DICTATION_TEST_LONG:-1}"
case "$LONG" in 0 | 1 | only) ;; *) echo "DICTATION_TEST_LONG must be 0, 1 or only, not $LONG" >&2; exit 64 ;; esac

if [ "$LONG" != only ]; then
echo "=== left ⌥⌥ state machine (--probe-option-double-tap) ==="
taps() { printf '%b' "$1" | "$BIN" --probe-option-double-tap | tr '\n' ' ' | sed 's/ $//'; }
check '[ "$(taps "down 0\nup 0.1\ndown 0.3\nup 0.4\n")" = "fire 0.4" ]'              "two quick clean taps fire on the second release"
check '[ -z "$(taps "down 0\nup 0.1\ndown 0.3\nup 0.7\n")" ]'                         "a second press held 0.4 s is not a tap"
check '[ -z "$(taps "down 0\nup 0.4\ndown 0.5\nup 0.6\n")" ]'                         "a first press held 0.4 s is not a tap"
check '[ -z "$(taps "down 0\nup 0.1\ndown 0.6\nup 0.7\n")" ]'                         "a 0.5 s gap between taps is too long"
check '[ -z "$(taps "down 0\nup 0.1\nkey 0.2\ndown 0.3\nup 0.4\n")" ]'                "a key typed between the taps cancels it"
check '[ -z "$(taps "down 0 dirty\nup 0.1\ndown 0.3\nup 0.4\n")" ]'                   "a first tap with another modifier held does not count"
check '[ -z "$(taps "down 0\nup 0.1\ndown 0.3 dirty\nup 0.4\n")" ]'                   "a second tap with another modifier held does not count"
check '[ "$(taps "down 0\nup 0.1\ndown 0.3\nup 0.4\ndown 0.6\nup 0.7\n")" = "fire 0.4" ]' "a third tap does not fire again"
check '[ "$(taps "down 0\nup 0.1\ndown 0.3\nup 0.4\ndown 0.6\nup 0.7\ndown 0.9\nup 1.0\n")" = "fire 0.4 fire 1.0" ]' "four taps are two double taps"
check '[ "$(taps "down 0\nup 0.1\ndown 5\nup 5.1\ndown 5.3\nup 5.4\n")" = "fire 5.4" ]' "a stale first tap is forgotten; the next pair fires"
check '[ -z "$(taps "up 0.1\ndown 0.3\nup 0.4\n")" ]'                                 "a release with no press seen does not count"
check '[ "$(taps "rdown 0\nrup 0.1\nrdown 0.3\nrup 0.4\n")" = "fire-right 0.4" ]'          "Right Option double tap fires on its own side (raw)"
check '[ -z "$(taps "down 0\nup 0.1\nrdown 0.3\nrup 0.4\n")" ]'                          "one tap of each Option is not a double tap"
check '[ "$(taps "rdown 0\nrup 0.1\ndown 0.3\nup 0.4\ndown 0.6\nup 0.7\n")" = "fire 0.7" ]' "a right tap then a left double tap fires left"

fi
WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-gpt-dictate.XXXXXX")"; chmod 700 "$WORK"
SERVER_PID=""
cleanup() { if [ -n "$SERVER_PID" ]; then kill "$SERVER_PID" 2>/dev/null || true; fi; rm -rf "$WORK"; }
trap cleanup EXIT

b64url() { printf '%s' "$1" | base64 | tr '+/' '-_' | tr -d '='; }
jwt_exp() { printf '%s.%s.sig' "$(b64url '{"alg":"none"}')" "$(b64url "{\"exp\":$1}")"; }
now=$(date +%s)
audio="$WORK/clip.wav"
# 1 s of a quiet tone: the fake never decodes it, and silence would stop at the gate.
. "$ROOT/tool/lib/fixture-wav.sh"
fixture_wav "$audio" 1 0.1

start_fake() { # SCENARIO
  if [ -n "$SERVER_PID" ]; then kill "$SERVER_PID" 2>/dev/null || true; wait "$SERVER_PID" 2>/dev/null || true; fi
  : > "$WORK/requests.jsonl"
  # Emptied here, not only by the server's own redirection: that runs in the background, and on a busy Mac the wait
  # below read the previous server's NEW_ACCESS line, stopped at once and found no port (2026-12-30).
  : > "$WORK/server.out"
  bun "$ROOT/tool/lib/gpt-dictate-fake-server.ts" "$1" "$WORK/requests.jsonl" > "$WORK/server.out" 2>&1 &
  SERVER_PID=$!
  # Until it says it listens, or is gone: 5 s were too short on a busy Mac (issue 660). 60 s is only the net under a hang.
  local end=$((SECONDS + 60))
  until grep -q '^NEW_ACCESS ' "$WORK/server.out" 2>/dev/null; do
    kill -0 "$SERVER_PID" 2>/dev/null && [ "$SECONDS" -lt "$end" ] || break
    sleep 0.05
  done
  PORT="$(awk '/^PORT /{print $2}' "$WORK/server.out")"
  NEW_ACCESS="$(awk '/^NEW_ACCESS /{print $2}' "$WORK/server.out")"
  [ -n "$PORT" ] || { echo "fake server did not start: $(cat "$WORK/server.out")" >&2; exit 1; }
}
write_auth() { # ACCESS_TOKEN
  mkdir -p "$WORK/codex-home"; chmod 700 "$WORK/codex-home"
  cat > "$WORK/codex-home/auth.json" <<JSON
{"OPENAI_API_KEY": null, "auth_mode": "chatgpt", "last_refresh": "2026-11-01T00:00:00Z",
 "tokens": {"access_token": "$1", "account_id": "acct-keep-me", "id_token": "idt-old", "refresh_token": "rt-1"}}
JSON
  chmod 600 "$WORK/codex-home/auth.json"
}
run_cli() { # ARGS...
  rc=0
  out="$(DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
         DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" "$BIN" gpt-dictate "$@" 2>"$WORK/stderr")" || rc=$?
}
field() { /usr/bin/jq -r "$1" "$WORK/codex-home/auth.json"; }
probe_opus() { # SRC [ENV...]
  local src="$1"; shift
  mkdir -p "$WORK/op"; rm -f "$WORK/op"/*
  rc=0; out="$(env "$@" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
    "$BIN" --probe-opus-dictation "$src" "$WORK/op" 2>"$WORK/stderr")" || rc=$?
}
FF="$(command -v ffmpeg || { [ -x /opt/homebrew/bin/ffmpeg ] && echo /opt/homebrew/bin/ffmpeg; } || true)"

if [ "$LONG" != only ]; then

echo "=== a token close to expiry is refreshed, saved, then used ==="
start_fake refresh-ok
write_auth "$(jwt_exp $((now + 3600)))"
run_cli transcribe "$audio"
check '[ "$rc" = 0 ] && [ "$out" = "hello from the fake" ]'          "exit 0 and the trimmed text on stdout"
check '[ "$(field .tokens.access_token)" = "$NEW_ACCESS" ]'           "the new access token was written back"
check '[ "$(field .tokens.refresh_token)" = "rt-2" ]'                 "the rotated refresh token was written back"
check '[ "$(field .tokens.account_id)" = "acct-keep-me" ] && [ "$(field .auth_mode)" = "chatgpt" ] && [ "$(field .OPENAI_API_KEY)" = "null" ]' "every other field was kept"
check '[ "$(field .last_refresh)" != "2026-11-01T00:00:00Z" ]'         "last_refresh was stamped"
check '[ "$(stat -f %Lp "$WORK/codex-home/auth.json")" = 600 ]'             "auth.json stays mode 0600"
check '[ -z "$(ls "$WORK/codex-home" | grep tmp)" ]'                        "no temporary file left behind"
check 'grep -q "\"grant_type\":\"refresh_token\"" "$WORK/requests.jsonl" && grep -q "\"client_id\":\"app_EMoamEEZ73f0CkXaXp7hrann\"" "$WORK/requests.jsonl"' "the refresh is Codex's request (grant type, client id)"
check 'grep -q "\"bearerIsNew\":true,\"name\":\"audio.wav\"" "$WORK/requests.jsonl"' "the upload used the new token and a multipart file named audio.wav"

echo "=== two processes refreshing at once: one refresh, both transcribe ==="
# The refresh token rotates: a second refresh with "rt-1" is refused. The lock on
# auth.json.lock makes the second process wait, re-read, and use the new token.
start_fake slow-refresh
write_auth "$(jwt_exp $((now + 3600)))"
envs=(DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token")
rc1=0; rc2=0
env "${envs[@]}" "$BIN" gpt-dictate transcribe "$audio" >"$WORK/o1" 2>/dev/null & p1=$!
env "${envs[@]}" "$BIN" gpt-dictate transcribe "$audio" >"$WORK/o2" 2>/dev/null & p2=$!
wait "$p1" || rc1=$?; wait "$p2" || rc2=$?
check '[ "$rc1" = 0 ] && [ "$rc2" = 0 ] && [ "$(cat "$WORK/o1")" = "hello from the fake" ] && [ "$(cat "$WORK/o2")" = "hello from the fake" ]' "both exit 0 with the text"
check '[ "$(grep -c oauth/token "$WORK/requests.jsonl")" = 1 ] && [ "$(field .tokens.refresh_token)" = "rt-2" ]' "exactly one refresh; the rotated token is saved"

echo "=== a fresh token the service refuses is refreshed once and retried ==="
start_fake revoked
write_auth "$(jwt_exp $((now + 9 * 86400)))"
run_cli transcribe "$audio"
check '[ "$rc" = 0 ] && [ "$out" = "hello from the fake" ]'          "401, refresh, retry, text"
check '[ "$(grep -c backend-api/transcribe "$WORK/requests.jsonl")" = 2 ] && [ "$(grep -c oauth/token "$WORK/requests.jsonl")" = 1 ]' "exactly two uploads and one refresh"

echo "=== a fresh token is used as is ==="
start_fake fresh
write_auth "$(jwt_exp $((now + 9 * 86400)))"
before="$(shasum "$WORK/codex-home/auth.json")"
run_cli transcribe "$audio"
check '[ "$rc" = 0 ] && [ "$out" = "fresh token ok" ]'                "text with the stored token"
check '[ "$(grep -c oauth/token "$WORK/requests.jsonl")" = 0 ] && [ "$before" = "$(shasum "$WORK/codex-home/auth.json")" ]' "no refresh, auth.json untouched"

echo "=== a refused refresh means: sign in again ==="
start_fake refresh-denied
write_auth "$(jwt_exp $((now - 60)))"
before="$(shasum "$WORK/codex-home/auth.json")"
run_cli transcribe "$audio"
check '[ "$rc" = 2 ] && grep -q "gpt-dictate login" "$WORK/stderr" && grep -q "Application Support/dictation/dictation" "$WORK/stderr"' "exit 2, and the message names the login command with the installed path"
check '[ "$before" = "$(shasum "$WORK/codex-home/auth.json")" ]'            "auth.json untouched"
check '! grep -q "rt-1" "$WORK/stderr"'                               "no token in the message"

echo "=== nothing heard, no sign-in, usage ==="
start_fake empty-text
write_auth "$(jwt_exp $((now + 9 * 86400)))"
run_cli transcribe "$audio"
check '[ "$rc" = 3 ]'                                                 "an empty transcript exits 3"
fixture_wav "$WORK/silent.wav" 1 0
: > "$WORK/requests.jsonl"
run_cli transcribe "$WORK/silent.wav"
check '[ "$rc" = 3 ] && [ "$(grep -c backend-api "$WORK/requests.jsonl" || true)" = 0 ]' "a silent recording exits 3 and is never uploaded (the silence gate)"
check 'grep -q "nothing heard: the microphone was silent" "$WORK/stderr"' "and says nothing was heard"
fixture_wav "$WORK/quiet.wav" 2 0.003
run_cli transcribe "$WORK/quiet.wav"
check '[ "$rc" = 3 ] && [ "$(grep -c backend-api "$WORK/requests.jsonl" || true)" = 0 ]' "a very quiet recording exits 3 and is never uploaded"
check 'grep -q "Microphone very quiet: move closer or raise its input volume (2000 ms of audio, 0 ms above -45 dBFS" "$WORK/stderr"' "and says what helps, with the numbers"
check 'grep -q "quiet.wav levels: 2000 ms of audio, .*; rejected, very quiet" "$WORK/stderr"' "the log line has the check's numbers"
run_cli transcribe "$audio"
check '[ "$rc" = 3 ] && grep -q "levels: .* dBFS; accepted" "$WORK/stderr"' "an accepted recording's numbers are logged too"
rm -f "$WORK/codex-home/auth.json"
run_cli transcribe "$audio"
check '[ "$rc" = 2 ]'                                                 "no auth.json exits 2"
run_cli transcribe
check '[ "$rc" = 64 ]'                                                "a missing file argument exits 64"

echo "=== proxy mode: a transcription proxy with a static key, no ChatGPT sign-in ==="
# DICTATION_GPT_PROXY_URL and DICTATION_GPT_PROXY_KEY_FILE (dictation-core chatgpt::proxy). The sign-in folder holds an
# auth.json whose token has expired and has no refresh token: proxy mode must never read it (it would fail with "the
# token expired and there is no refresh token"), refresh it or take its lock.
start_fake refresh-ok
mkdir -p "$WORK/codex-home"; chmod 700 "$WORK/codex-home"
printf '{"tokens": {"access_token": "not-a-jwt", "refresh_token": ""}}' > "$WORK/codex-home/auth.json"; chmod 600 "$WORK/codex-home/auth.json"
rm -f "$WORK/codex-home/auth.json.lock"
auth_sum="$(shasum "$WORK/codex-home/auth.json")"
printf '  proxy-key-0123456789abcdef\n' > "$WORK/proxy-key"; chmod 600 "$WORK/proxy-key"
PURL="http://127.0.0.1:$PORT/proxy/transcribe"
run_proxy() { # URL KEYFILE ARGS... (either may be empty: unset)
  local u="$1" k="$2"; shift 2
  local e=(DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token")
  [ -n "$u" ] && e+=(DICTATION_GPT_PROXY_URL="$u")
  [ -n "$k" ] && e+=(DICTATION_GPT_PROXY_KEY_FILE="$k")
  rc=0; out="$(env "${e[@]}" "$BIN" gpt-dictate "$@" 2>"$WORK/stderr")" || rc=$?
}
: > "$WORK/requests.jsonl"
run_proxy "$PURL" "$WORK/proxy-key" transcribe "$audio"
check '[ "$rc" = 0 ] && [ "$out" = "hello from the proxy" ]'          "the proxy's text, trimmed, exit 0"
check '[ "$(wc -l < "$WORK/requests.jsonl" | tr -d " ")" = 1 ] && grep -q "\"path\":\"/proxy/transcribe\",\"bearerIsProxyKey\":true" "$WORK/requests.jsonl"' "one request, to the proxy, with the key file's key (trimmed) as the Bearer"
check '! grep -q "chatgpt-account-id\|oauth/token\|backend-api" "$WORK/requests.jsonl"' "no account header, no refresh, nothing to ChatGPT"
check 'grep -q "\"name\":\"audio.wav\"" "$WORK/requests.jsonl"'      "the same multipart file field"
check '[ "$auth_sum" = "$(shasum "$WORK/codex-home/auth.json")" ] && [ ! -e "$WORK/codex-home/auth.json.lock" ]' "auth.json untouched and its lock never taken"
check '! grep -q "proxy-key-0123456789abcdef" "$WORK/stderr"'         "the key is never printed"
run_proxy "$PURL" "$WORK/proxy-key" status
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".proxy.mode == \"on\" and .proxy.key_ok == true and .proxy.polish == \"off\"" >/dev/null <<<"$out"' "status: proxy on, key readable, polish off (exit 0, no sign-in needed)"
check '! grep -q "proxy-key-0123456789abcdef" <<<"$out"'              "status never shows the key"
printf 'wrong-key\n' > "$WORK/wrong-key"; chmod 600 "$WORK/wrong-key"
: > "$WORK/requests.jsonl"
run_proxy "$PURL" "$WORK/wrong-key" transcribe "$audio"
check '[ "$rc" = 1 ] && grep -q "transcription proxy http://127.0.0.1:$PORT/proxy/transcribe answered HTTP 401" "$WORK/stderr"' "a 401 is a plain error naming the proxy (exit 1, not a sign-in)"
check '[ "$(wc -l < "$WORK/requests.jsonl" | tr -d " ")" = 1 ] && ! grep -q "wrong-key" "$WORK/stderr"' "one request, no refresh, no retry, the key not printed"
chmod 644 "$WORK/proxy-key"
: > "$WORK/requests.jsonl"
run_proxy "$PURL" "$WORK/proxy-key" transcribe "$audio"
check '[ "$rc" = 1 ] && grep -q "mode 0644" "$WORK/stderr" && [ ! -s "$WORK/requests.jsonl" ]' "a key file others may read is refused, nothing sent"
chmod 600 "$WORK/proxy-key"
run_proxy "$PURL" "" transcribe "$audio"
check '[ "$rc" = 1 ] && grep -q "DICTATION_GPT_PROXY_KEY_FILE" "$WORK/stderr" && [ ! -s "$WORK/requests.jsonl" ]' "only the URL set: a configuration error, nothing sent (never ChatGPT)"
run_proxy "" "$WORK/proxy-key" transcribe "$audio"
check '[ "$rc" = 1 ] && grep -q "DICTATION_GPT_PROXY_URL" "$WORK/stderr" && [ ! -s "$WORK/requests.jsonl" ]' "only the key file set: a configuration error, nothing sent"
run_proxy "$PURL" "" status
check '[ "$rc" = 78 ] && /usr/bin/jq -e ".proxy.mode == \"misconfigured\"" >/dev/null <<<"$out"' "status: misconfigured, exit 78"
check '[ "$auth_sum" = "$(shasum "$WORK/codex-home/auth.json")" ] && [ ! -e "$WORK/codex-home/auth.json.lock" ]' "auth.json still untouched"
# The same through the settings folder's config.toml ([gpt_proxy], a relative key file under the folder).
cp "$WORK/proxy-key" "$DICTATION_CONFIG_DIR/proxy-key"; chmod 600 "$DICTATION_CONFIG_DIR/proxy-key"
[ -e "$DICTATION_CONFIG_DIR/config.toml" ] && cp "$DICTATION_CONFIG_DIR/config.toml" "$WORK/config.toml.saved"
printf '[gpt_proxy]\nurl = "%s"\nkey_file = "proxy-key"\n' "$PURL" >> "$DICTATION_CONFIG_DIR/config.toml"
: > "$WORK/requests.jsonl"
run_proxy "" "" transcribe "$audio"
check '[ "$rc" = 0 ] && [ "$out" = "hello from the proxy" ] && grep -q "\"bearerIsProxyKey\":true" "$WORK/requests.jsonl"' "config.toml [gpt_proxy] turns proxy mode on the same way"
if [ -e "$WORK/config.toml.saved" ]; then mv "$WORK/config.toml.saved" "$DICTATION_CONFIG_DIR/config.toml"; else rm -f "$DICTATION_CONFIG_DIR/config.toml"; fi
rm -f "$DICTATION_CONFIG_DIR/proxy-key"

echo "=== sign-in through inkwire-core: browser (loopback with PKCE) by default, device code with --device ==="
# The browser is a stand-in that approves at once: DICTATION_GPT_BROWSER runs it with the URL,
# and it follows the fake's /oauth/authorize redirect to the core's listener on 127.0.0.1.
# A codex on PATH would record its use: the login must never run it.
start_fake fresh
rm -f "$WORK/codex-home/auth.json"
mkdir -p "$WORK/bin"
printf '#!/bin/sh\necho "$@" >> "%s/codex-ran"\n' "$WORK" > "$WORK/bin/codex"
printf '#!/bin/sh\necho browser >> "%s/browser-ran"\nexec /usr/bin/curl -s -L -o /dev/null --max-time 10 "$1"\n' "$WORK" > "$WORK/bin/browser"
chmod +x "$WORK/bin/codex" "$WORK/bin/browser"
login_cli() { # ARGS...
  rc=0
  out="$(PATH="$WORK/bin:$PATH" DICTATION_GPT_BROWSER="$WORK/bin/browser" DICTATION_GPT_AUTH_ISSUER="http://127.0.0.1:$PORT" \
         DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
         DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" "$BIN" "$@" 2>"$WORK/stderr")" || rc=$?
}
login_cli gpt-dictate login --wait-seconds 20
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".ok and .email == \"signin@example.com\" and .plan == \"plus\" and .replaced == false" <<<"$out" >/dev/null' "login: the browser sign-in, exit 0, JSON names the account"
check '[ -s "$WORK/browser-ran" ] && grep -q "Sign in to ChatGPT in the browser that opens" "$WORK/stderr"' "the browser was opened, and the page was also printed for opening by hand"
check 'grep "/oauth/authorize" "$WORK/requests.jsonl" | /usr/bin/jq -e "select(.client_id == \"app_EMoamEEZ73f0CkXaXp7hrann\" and .method == \"S256\" and (.redirect | test(\"^http://127[.]0[.]0[.]1:(1455|1457)/auth/callback$\")))" >/dev/null' "Codex's authorize request: its client id, S256, the literal 127.0.0.1 on 1455 or 1457"
check 'grep -q "\"grant_type\":\"authorization_code\",\"code\":\"code-b\"" "$WORK/requests.jsonl"' "the code was exchanged once, with the PKCE verifier the fake checked"
check '[ "$(field .tokens.account_id)" = "acct-signin" ] && [ "$(field .tokens.refresh_token)" = "rt-1" ] && [ "$(field .auth_mode)" = "chatgpt" ] && [ "$(stat -f %Lp "$WORK/codex-home/auth.json")" = 600 ]' "auth.json saved in Codex's layout, mode 0600"
check '[ ! -e "$WORK/codex-ran" ]' "codex was never run"
check '! grep -q "rt-1\|code-b" "$WORK/stderr"' "no token or code on stderr"
run_cli status
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".signed_in and .plan == \"plus\" and .email_domain == \"example.com\"" <<<"$out" >/dev/null' "status reads the new sign-in through the core"
run_cli transcribe "$audio"
check '[ "$rc" = 0 ] && [ "$out" = "fresh token ok" ]' "and a dictation transcribes with it"
before="$(shasum "$WORK/codex-home/auth.json")"
login_cli gpt-dictate login --expect-email someone@example.org --wait-seconds 20
check '[ "$rc" = 2 ] && grep -q "should use someone@example.org" "$WORK/stderr" && [ "$before" = "$(shasum "$WORK/codex-home/auth.json")" ]' "the wrong account: exit 2 (start again), nothing saved"
login_cli gpt-dictate login --device --wait-seconds 20
check '[ "$rc" = 0 ] && grep -q "enter the code ABCD-1234" "$WORK/stderr" && /usr/bin/jq -e ".ok and .replaced == true" <<<"$out" >/dev/null' "login --device: the code printed, approved after a pending poll, the sign-in replaced"
check 'grep -q "\"grant_type\":\"authorization_code\",\"code\":\"code-d\"" "$WORK/requests.jsonl"' "the device code's exchange"
login_cli signin start
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".user_code == \"ABCD-1234\" and (.verification_url | endswith(\"/codex/device\"))" <<<"$out" >/dev/null && [ -s "$WORK/codex-home/signin-pending.json" ]' "signin start: the link and the code as JSON, the pending sign-in saved"
login_cli signin finish --expect-email signin@example.com --wait-seconds 20
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".ok and .email == \"signin@example.com\"" <<<"$out" >/dev/null' "signin finish: approved and saved"
login_cli gpt-dictate login --browser --device
check '[ "$rc" = 64 ]' "--browser and --device together are a usage error"
login_cli signin start --expect-email a@b.c
check '[ "$rc" = 64 ]' "signin start takes no options"
check '[ ! -e "$WORK/codex-ran" ]' "codex was never run, by any of them"

if [ -n "$FF" ]; then
  echo "=== a Left Option dictation uploads Ogg Opus, encoded while it records (--probe-opus-dictation) ==="
  # The recorder's growing WAV is simulated: written in eight pieces over 2.4 s while the
  # encoder polls it once a second (OpusUpload.swift), then finished and sent as ⌥⌥ sends it.
  fixture_wav "$WORK/dict.wav" 20 0.1
  start_fake fresh
  write_auth "$(jwt_exp $((now + 9 * 86400)))"   # the 25-minute case wrote this before it moved to the release tier
  probe_opus "$WORK/dict.wav"
  obytes="$(/usr/bin/jq -r .ogg_bytes <<<"$out" 2>/dev/null)"
  wbytes="$(stat -f %z "$WORK/dict.wav")"
  check '[ "$rc" = 0 ] && [ "$(/usr/bin/jq -r .text <<<"$out")" = "fresh token ok" ]'             "transcribed (exit $rc)"
  check '[ "$(/usr/bin/jq -r .same_as_whole <<<"$out")" = true ]'                                  "the Ogg file encoded while the WAV grew equals the core encoding the finished WAV at once"
  check 'tail -1 "$WORK/requests.jsonl" | /usr/bin/jq -e --argjson n "${obytes:-0}" ".name == \"audio.ogg\" and .size == \$n" >/dev/null' "the server got it as audio.ogg, all $obytes bytes"
  check '[ -n "$obytes" ] && [ "$obytes" != null ] && [ "$obytes" -lt $((wbytes / 6)) ]'           "Ogg Opus $obytes bytes against the WAV's $wbytes (under a sixth)"
  check 'grep -q "Ogg Opus $obytes bytes to upload (WAV $wbytes)" "$WORK/stderr"'                   "the log says what was sent and what the WAV was"
  check '[ "$(/usr/bin/jq -r .ogg_left <<<"$out")" = false ]'                                       "the Ogg file is deleted once the transcript is in"
  start_fake fresh
  probe_opus "$WORK/dict.wav" DICTATION_GPT_UPLOAD=wav
  check '[ "$rc" = 0 ] && [ "$(/usr/bin/jq -r .ogg_bytes <<<"$out")" = null ] && tail -1 "$WORK/requests.jsonl" | grep -q "\"name\":\"audio.wav\""' "DICTATION_GPT_UPLOAD=wav sends the WAV"
  start_fake fresh
  printf 'RIFF' > "$WORK/broken.wav"; head -c 100000 /dev/urandom >> "$WORK/broken.wav"
  probe_opus "$WORK/broken.wav"
  check '[ "$(/usr/bin/jq -r .ogg_bytes <<<"$out")" = null ] && grep -Eq "Ogg Opus copy of gpt-probe.wav (failed|dropped)" "$WORK/stderr" && tail -1 "$WORK/requests.jsonl" | grep -q "\"name\":\"audio.wav\""' "a WAV the encoder cannot read falls back to the WAV, and says so"

else
  echo "  SKIP  ffmpeg is not installed"
fi

echo "=== the upload body streams from the recording: nothing staged in TMPDIR, even mid-upload ==="
# Until 2026-11-29 the body was staged in TMPDIR as inkwire-upload-*.part while it
# uploaded; now it streams from the recording (StreamedUpload.swift). Look while the
# request is in flight (slow-transcribe holds the answer for 5 s): userTempDir honours
# TMPDIR, so a staged copy would show here.
start_fake slow-transcribe
write_auth "$(jwt_exp $((now + 9 * 86400)))"
mkdir -p "$WORK/tmp"
TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
  "$BIN" gpt-dictate transcribe "$audio" >"$WORK/slow.out" 2>/dev/null &
slow_pid=$!
for _ in $(seq 1 50); do grep -q backend-api/transcribe "$WORK/requests.jsonl" && break; sleep 0.1; done
staged="$(ls -A "$WORK/tmp" | wc -l | tr -d ' ')"
slow_rc=0; wait "$slow_pid" || slow_rc=$?
check '[ "$staged" = 0 ]'                                                                        "while uploading, nothing sits in TMPDIR (found $staged)"
check '[ "$slow_rc" = 0 ] && [ "$(cat "$WORK/slow.out")" = "too late" ] && [ -z "$(ls -A "$WORK/tmp")" ]' "the answer arrives, and still nothing in TMPDIR"
sha="$(shasum -a 256 "$audio" | cut -d" " -f1)"
check 'tail -1 "$WORK/requests.jsonl" | /usr/bin/jq -e --arg s "$sha" ".sha256 == \$s and .transferEncoding == null" >/dev/null' "the server got the recording's exact bytes, not chunked"

echo "=== polish.toml and the polish step (dictation polish) ==="
POLISH_REAL="$ROOT/examples/polish.toml"
check '"$BIN" polish lint --file "$POLISH_REAL" | grep -q "^ok: "'      "the shipped example polish.toml lints"
bad_polish() { printf '%s\n' "$1" > "$WORK/polish-bad.toml"; "$BIN" polish lint --file "$WORK/polish-bad.toml" 2>&1 >/dev/null; }
P_OK='schema = 1
default_template = "a"
default_model = "m"
[[template]]
id = "a"
name = "A"
prompt = "Task: keep the words and fix the punctuation only."
[[model]]
id = "m"
model = "gpt-x"
label = "x"
effort = "low"'
check '[ -z "$(bad_polish "$P_OK")" ]'                                 "a minimal valid file passes"
printf '%s\n' "$P_OK" | sed 's/default_template = "a"/default_template = "zz"/' > "$WORK/p1.toml"
printf '%s\n' "$P_OK" | sed 's/effort = "low"/effort = "turbo"/' > "$WORK/p2.toml"
{ printf '%s\n' "$P_OK"; printf '[[template]]\nid = "a"\nname = "A2"\nprompt = "Task: a second template with the same id as the first."\n'; } > "$WORK/p3.toml"
lint_err() { "$BIN" polish lint --file "$1" 2>&1 >/dev/null || true; }   # it exits 2; pipefail must not see that
check 'grep -q "default_template .zz. is not" <<<"$(lint_err "$WORK/p1.toml")"' "a default template that does not exist is refused"
check 'grep -q "effort .turbo. is not" <<<"$(lint_err "$WORK/p2.toml")"'    "an unknown reasoning effort is refused"
check 'grep -q "used twice" <<<"$(lint_err "$WORK/p3.toml")"'               "a template id used twice is refused"
polish() { DICTATION_POLISH_FILE="$POLISH_REAL" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" \
  DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" "$BIN" polish try "$@"; }
start_fake fresh
write_auth "$(jwt_exp $((now + 9 * 86400)))"
rc=0; pout="$(polish "so um first the login page no wait the settings page" 2>/dev/null)" || rc=$?
check '[ "$rc" = 0 ] && [ "$pout" = "so um first the login page no wait the settings page [polished]" ]' "the streamed answer is read (deltas, done event)"
req="$(grep codex/responses "$WORK/requests.jsonl" | tail -1)"
check '/usr/bin/jq -e ".model == \"gpt-6.1-terra\" and .effort == \"low\" and .service_tier == \"priority\" and .store == false and .stream == true and .tool_choice == \"none\"" >/dev/null <<<"$req"' "default model terra-fast: gpt-6.1-terra, effort low, priority tier, store false, no tools"
check '/usr/bin/jq -e ".account == \"acct-keep-me\" and .has_keyterms and .instructions_has_task and (.instructions_head | startswith(\"You are a text filter\"))" >/dev/null <<<"$req"' "shared rules + template as instructions; custom spelling and <transcript> in the message; the account id header"
rc=0; polish --template clean --model luna "um hello there" >/dev/null 2>&1 || rc=$?
req="$(grep codex/responses "$WORK/requests.jsonl" | tail -1)"
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".model == \"gpt-6-luna\" and .effort == \"none\" and .service_tier == null" >/dev/null <<<"$req"' "--template and --model pick the entry (luna: effort none, default tier)"
start_fake polish-reply
write_auth "$(jwt_exp $((now + 9 * 86400)))"
rc=0; polish "which river is the longest" >/dev/null 2>"$WORK/perr" || rc=$?
check '[ "$rc" = 1 ] && grep -q "opens like a reply" "$WORK/perr"'   "an answer that opens like a chat reply is rejected (the bridge then types the raw text)"
start_fake polish-error
write_auth "$(jwt_exp $((now + 9 * 86400)))"
rc=0; polish "hello there" >/dev/null 2>"$WORK/perr" || rc=$?
check '[ "$rc" = 1 ] && grep -q "HTTP 500" "$WORK/perr"'               "a server error exits 1 with the status"
start_fake revoked
write_auth "$(jwt_exp $((now + 9 * 86400)))"
rc=0; pout="$(polish "hello there" 2>/dev/null)" || rc=$?
check '[ "$rc" = 0 ] && [ "$(grep -c oauth/token "$WORK/requests.jsonl")" = 1 ] && [ "$(grep -c codex/responses "$WORK/requests.jsonl")" = 2 ]' "a refused token is refreshed once and the polish resent"

echo "=== each style on the newest model of its family (dictation-core polish_models, 2026-11-30) ==="
# The account's Codex model list, from the fake: fetched once, cached in DICTATION_POLISH_MODELS_FILE,
# each style sent to the newest listed version of its family that keeps its effort and tier and is
# open to the plan; the configured name when the list fails, lacks the family or the pick fails.
jwt_plus() { printf '%s.%s.sig' "$(b64url '{"alg":"none"}')" "$(b64url "{\"exp\":$1,\"https://api.openai.com/auth\":{\"chatgpt_plan_type\":\"plus\"}}")"; }
PM="$WORK/polish-models.json"
pm_env() { DICTATION_POLISH_FILE="$POLISH_REAL" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" \
  DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" DICTATION_POLISH_MODELS_FILE="$PM" "$@"; }
pm_try() { pm_env "$BIN" polish try "$@"; }
last_polish() { grep codex/responses "$WORK/requests.jsonl" | tail -1; }
start_fake models-newer
write_auth "$(jwt_plus $((now + 9 * 86400)))"
rm -f "$PM"
rc=0; mout="$(pm_env "$BIN" polish models 2>/dev/null)" || rc=$?
sent() { /usr/bin/jq -r --arg id "$1" '.models[] | select(.id == $id) | .sent' <<<"$mout"; }
check '[ "$rc" = 0 ] && [ "$(sent terra-fast)" = gpt-6.2-terra ] && [ "$(sent terra)" = gpt-6.2-terra ]' "a newer terra in the list: terra fast and terra are sent to gpt-6.2-terra"
check '[ "$(sent sol)" = gpt-6.2-sol ] && [ "$(sent luna-low)" = gpt-6-luna ] && [ "$(sent luna)" = gpt-6-luna ]' "sol stays (nothing newer); luna stays (gpt-6.3-luna is hidden, gpt-6.2-luna is Pro-only)"
check '/usr/bin/jq -e ".listed == 7 and (.list_fetched | type == \"string\")" >/dev/null <<<"$mout"' "the list's 7 models are cached, with the time fetched"
mreq="$(grep codex/models "$WORK/requests.jsonl" | tail -1)"
check '[ "$(grep -c codex/models "$WORK/requests.jsonl")" = 1 ] && /usr/bin/jq -e ".client_version == \"999.0.0\" and .account == \"acct-keep-me\" and .bearer" >/dev/null <<<"$mreq"' "one GET of the list, with the sign-in's token and account id and a client_version that hides nothing"
rc=0; pout="$(pm_try "hello there" 2>"$WORK/perr")" || rc=$?
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".model == \"gpt-6.2-terra\" and .effort == \"low\" and .service_tier == \"priority\"" >/dev/null <<<"$(last_polish)"' "the polish goes to gpt-6.2-terra with terra fast's own effort and tier"
check 'grep -q "\"model\":\"terra-fast\",\"sent\":\"gpt-6.2-terra\"" "$WORK/perr" && [ "$(grep -c codex/models "$WORK/requests.jsonl")" = 1 ]' "try names the model sent; the cached list is not fetched again the same day"
rc=0; pm_try --model luna "um hello there" >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".model == \"gpt-6-luna\" and .effort == \"none\" and .service_tier == null" >/dev/null <<<"$(last_polish)"' "luna light keeps gpt-6-luna and effort none"
start_fake models-newer-refused
write_auth "$(jwt_plus $((now + 9 * 86400)))"
rm -f "$PM"
rc=0; pout="$(pm_try "hello there" 2>/dev/null)" || rc=$?
check '[ "$rc" = 0 ] && [ "$pout" = "hello there [polished]" ] && grep -q "\"model\":\"gpt-6.2-terra\",\"refused\":true" "$WORK/requests.jsonl" && /usr/bin/jq -e ".model == \"gpt-6.1-terra\"" >/dev/null <<<"$(last_polish)"' "the newer model refused: the configured gpt-6.1-terra answers at once"
start_fake models-retired
write_auth "$(jwt_plus $((now + 9 * 86400)))"
rm -f "$PM"
rc=0; pm_try "hello there" >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".model == \"gpt-7-terra\" and .effort == \"low\"" >/dev/null <<<"$(last_polish)"' "a retiring gpt-6.1-terra follows the list's upgrade to gpt-7-terra"
start_fake fresh
write_auth "$(jwt_plus $((now + 9 * 86400)))"
rm -f "$PM"
rc=0; pm_try "hello there" >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".model == \"gpt-6.1-terra\"" >/dev/null <<<"$(last_polish)" && /usr/bin/jq -e ".fetched_at == 0 and .attempted_at > 0" "$PM" >/dev/null' "no list (HTTP 404): the configured gpt-6.1-terra, and the failed try is stamped"
rc=0; pm_try "hello there" >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 0 ] && [ "$(grep -c codex/models "$WORK/requests.jsonl")" = 1 ]' "a failed list is not asked again within the hour"

echo "=== the polish step's limits (review 2026-11-21) ==="
# timeout_s bounds the whole streamed answer: each chunk restarts URLSession's
# idle timeout, so a trickled answer used to run its full length.
sed 's/^timeout_s = .*/timeout_s = 1/' "$POLISH_REAL" > "$WORK/polish-1s.toml"
start_fake polish-trickle
write_auth "$(jwt_exp $((now + 9 * 86400)))"
t0=$(date +%s); rc=0; polish --file "$WORK/polish-1s.toml" "hello there" >/dev/null 2>"$WORK/perr" || rc=$?
took=$(( $(date +%s) - t0 ))
check '[ "$rc" = 1 ] && [ "$took" -le 4 ] && grep -q "no complete answer within 1.1 s" "$WORK/perr"' "a slowly streamed answer is cut at timeout_s for the whole answer (1 s here), not left to stream its 15 s"
# The reply check ignores the fillers a dictation opens with (the polish drops them).
start_fake polish-heres
write_auth "$(jwt_exp $((now + 9 * 86400)))"
HERES="Here's the plan for Friday."
rc=0; pout="$(polish "um so here's the plan for friday" 2>/dev/null)" || rc=$?
check '[ "$rc" = 0 ] && [ "$pout" = "$HERES" ]'                         "a dictation opening with fillers before \"here's\" keeps its polish"
rc=0; polish "um what is the plan for friday" >/dev/null 2>"$WORK/perr" || rc=$?
check '[ "$rc" = 1 ] && grep -q "opens like a reply" "$WORK/perr"'     "an answer opening with \"here's\" to a question is still rejected"
# A dictation is busy while its polish is out: the footprint watchdog waits.
busy_probe() { DICTATION_POLISH_FILE="$1" DICTATION_POLISH_SELECTION="$WORK/no-selection.json" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" \
  DICTATION_GPT_POLISH_URL="http://127.0.0.1:$PORT/backend-api/codex/responses" DICTATION_GPT_REFRESH_URL="http://127.0.0.1:$PORT/oauth/token" \
  "$BIN" --probe-polish-busy "hello there" 2>/dev/null; }
start_fake fresh
write_auth "$(jwt_exp $((now + 9 * 86400)))"
bout="$(busy_probe "$POLISH_REAL")"
check 'grep -qx "busy before: false" <<<"$bout" && grep -qx "busy during: true" <<<"$bout" && grep -qx "busy at delivery: true" <<<"$bout" && grep -qx "busy after: false" <<<"$bout"' "a dictation counts as busy until its polished text is delivered (it used to end with the transcript)"
check 'grep -qx "delivered: hello there \[polished\]" <<<"$bout" && grep -qx "failure: -" <<<"$bout"' "the polished text is delivered"
start_fake polish-trickle
write_auth "$(jwt_exp $((now + 9 * 86400)))"
bout="$(busy_probe "$WORK/polish-1s.toml")"
check 'grep -qx "delivered: hello there" <<<"$bout" && grep -q "^failure: no answer from ChatGPT: no complete answer within 1.1 s" <<<"$bout" && grep -qx "busy after: false" <<<"$bout"' "a polish past its time delivers the raw text, with the reason, and is no longer busy"

echo "=== the corpus, the pill, the Polish view link (review 2026-11-21) ==="
cout="$(DICTATION_GPT_DICTATION_LOG="$WORK/corpus.jsonl" "$BIN" --probe-corpus-append 120)"
check '[ "$cout" = "records 120 of 120" ] && [ "$(stat -f %Lp "$WORK/corpus.jsonl")" = 600 ]' "120 records appended from 120 threads at once are all kept (mode 0600)"
rc=0; env -u DICTATION_GPT_DICTATION_LOG "$BIN" --probe-corpus-append 5 >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 64 ]'                                                 "the corpus probe refuses to write the real corpus"
pure="$("$BIN" --probe-polish-pure)"
check 'grep -qx "done polished -> Done | - | #30D158 | 0.3" <<<"$pure" && grep -qx "done raw 31 -> Raw text | polish failed: no complete answer within 8.1 s | #FF9F0A | 2.5" <<<"$pure"' "a failed polish shows an amber \"Raw text\" with the reason for 2.5 s, not a green Done"
check 'grep -q "^done raw 80 -> Raw text | polish failed: x\{63\}… |" <<<"$pure"' "a long reason is shortened to 64 characters"
check 'grep -qx "rest on refresh: changed=false busy=false -> false" <<<"$pure" && grep -qx "rest on refresh: changed=true busy=false -> true" <<<"$pure" && grep -qx "rest on refresh: changed=true busy=true -> false" <<<"$pure"' "a switch-file change rests the pill only when gpt-dictate's mode changed and nothing is in flight"
check 'grep -qx "polish view http://snippets.localhost:47621/polish" <<<"$pure"' "Edit templates opens the Polish view's own page"
check 'grep -qx "polish history http://snippets.localhost:47621/polish#history=structured" <<<"$pure"' "the template menu's \"prompt and history\" opens that template's history in the Polish view"
check 'grep -qx "keyterms add http://snippets.localhost:47621/keyterms?add=Siobhan%20Nguyen" <<<"$pure"' "the pill's \"Add keyterm\" item: the Keyterms page, the word filled in"
F1="fillers [um so here's the plan] -> [here's the plan]"; F2="fillers [嗯，那个 here's it] -> [here's it]"; F3="fillers [Okay, okay. Sure thing] -> [Sure thing]"
F4="fillers [umbrella stand] -> [umbrella stand]"; F5="fillers [so's your old man] -> [so's your old man]"
check 'grep -qxF "$F1" <<<"$pure" && grep -qxF "$F2" <<<"$pure" && grep -qxF "$F3" <<<"$pure"' "leading fillers are dropped (English, Chinese, repeated, with punctuation)"
check 'grep -qxF "$F4" <<<"$pure" && grep -qxF "$F5" <<<"$pure"'      "a word that only starts like a filler is kept"
own="$(DICTATION_GPT_PILL_STATE="$WORK/pill-owner.json" "$BIN" --probe-gpt-pill-owner 2>/dev/null)"
check 'grep -qx "late A while B records: mode=recording owner=B visible=true" <<<"$own"' "an earlier dictation's late progress, Done or failure leaves the next recording's pill alone"
check 'grep -qx "B polishing: mode=transcribing owner=B visible=true title=Polishing" <<<"$own" && grep -qx "B raw: mode=done owner=B visible=true title=Raw text" <<<"$own"' "the owner's Polishing and Raw text show"
check 'grep -qx "late B on the idle pill: mode=idle owner=- visible=true" <<<"$own"' "a late Done leaves the idle pill on screen (it used to hide it)"
check 'grep -qx "a failure before any recording: mode=failed owner=- visible=true" <<<"$own"' "a failure before any recording always shows"
start_fake fresh
check '[ "$("$BIN" --probe-snippets-editor "$PORT")" = "up true" ]'   "the editor check finds a server whose /health says snippets-editor"
kill "$SERVER_PID" 2>/dev/null || true; wait "$SERVER_PID" 2>/dev/null || true; SERVER_PID=""
check '[ "$("$BIN" --probe-snippets-editor "$PORT")" = "up false" ]'  "and none on a closed port"

echo "=== the Polish view's channel (dictation polish export|check|write) ==="
cp "$POLISH_REAL" "$WORK/pv.toml"
pdoc="$("$BIN" polish export --file "$WORK/pv.toml")"
check '/usr/bin/jq -e "(.digest | length) == 64 and (.templates | length) >= 6 and .default_template == \"structured\"" >/dev/null <<<"$pdoc"' "export: every template and model, with the file's digest"
wr="$(/usr/bin/jq '.expect_digest = .digest' <<<"$pdoc" | "$BIN" polish write --file "$WORK/pv.toml")"
check '/usr/bin/jq -e ".ok and (.changed | not)" >/dev/null <<<"$wr" && cmp -s "$POLISH_REAL" "$WORK/pv.toml"' "the tracked polish.toml is canonical (an unchanged write is a no-op)"
rc=0; out="$(/usr/bin/jq '.expect_digest = "stale"' <<<"$pdoc" | "$BIN" polish write --file "$WORK/pv.toml")" || rc=$?
check '[ "$rc" = 3 ] && /usr/bin/jq -e ".conflict" >/dev/null <<<"$out" && cmp -s "$POLISH_REAL" "$WORK/pv.toml"' "a stale page is refused (exit 3), the file untouched"
edited="$(/usr/bin/jq '.expect_digest = .digest | .templates[1].prompt = "Task: a new prompt with \"quotes\" and 中文 kept.\n" | .default_template = "clean"' <<<"$pdoc")"
rc=0; out="$("$BIN" polish write --file "$WORK/pv.toml" <<<"$edited")" || rc=$?
back="$("$BIN" polish export --file "$WORK/pv.toml")"
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".changed" >/dev/null <<<"$out" && [ "$(/usr/bin/jq -r .templates[1].prompt <<<"$back")" = "Task: a new prompt with \"quotes\" and 中文 kept." ] && [ "$(/usr/bin/jq -r .default_template <<<"$back")" = clean ]' "an edit is written and reads back exactly (quotes, Chinese, the new default)"
check 'grep -q "^# polish.toml" "$WORK/pv.toml"'                       "the file's header comments survive a write"
tq="$(printf "%s" "'''")"
bad="$(/usr/bin/jq --arg tq "$tq" --arg d "$(/usr/bin/jq -r .digest <<<"$back")" '.expect_digest = $d | .templates[0].prompt = ("Task: three quotes " + $tq + " in a row break the file format.")' <<<"$back")"
rc=0; out="$("$BIN" polish write --file "$WORK/pv.toml" <<<"$bad")" || rc=$?
check '[ "$rc" = 2 ] && grep -q "three single quotes" <<<"$out"'      "a prompt the file cannot hold is refused (exit 2)"

echo "=== status prints JSON, never a token ==="
write_auth "$(jwt_exp $((now + 9 * 86400)))"
run_cli status
check '[ "$rc" = 0 ] && /usr/bin/jq -e ".signed_in == true and (.access_token_expires | type == \"string\")" >/dev/null <<<"$out"' "signed in, with the expiry"
check '! grep -q "rt-1\|acct-keep-me\|eyJ" <<<"$out"'                 "no token or account id in the output"

echo "=== meter traces replay through the ambient rule (--probe-meter-replay) ==="
{ echo '# dictation meter trace v1'; for _ in $(seq 1 40); do printf -- '-62.0\t-58.0\n'; done
  for _ in $(seq 1 20); do printf -- '-30.0\t-26.0\n'; done; for _ in $(seq 1 20); do printf -- '-62.0\t-58.0\n'; done; } > "$WORK/trace.tsv"
rj="$("$BIN" --probe-meter-replay "$WORK/trace.tsv")"
check '/usr/bin/jq -e ".ticks == 80 and .floor == -62 and (.verdicts | length) == 80" >/dev/null <<<"$rj"' "every tick replayed; the floor is the room's level"
check '[ "$(/usr/bin/jq -r .verdicts <<<"$rj" | cut -c41-60)" = "ssssssssssssssssssss" ] && [ "$(/usr/bin/jq -r .verdicts <<<"$rj" | cut -c1-40 | tr -d .)" = "" ]' "room tone ambient, the speech stretch speech"
echo 'not a trace' > "$WORK/bad.tsv"
rc=0; "$BIN" --probe-meter-replay "$WORK/bad.tsv" >/dev/null 2>&1 || rc=$?
check '[ "$rc" = 2 ]'                                                 "a file that is not a trace exits 2"

echo "=== the ambient rule matches its reference (tool/meter-ambient, --probe-ambient-vector) ==="
( cd "$ROOT/tool/meter-ambient" && bun vectors.ts ) > "$WORK/vectors.tsv"
while IFS=$'\t' read -r name ticks want floor; do
  got="$(printf '%s\n' "$ticks" | "$BIN" --probe-ambient-vector)"
  check '[ "$got" = "$want	$floor" ]' "$name"
done < "$WORK/vectors.tsv"
check '[ "$(wc -l < "$WORK/vectors.tsv" | tr -d " ")" = 9 ]'          "all nine reference vectors ran"
t1="$(grep '^T1 ' "$WORK/vectors.tsv" | cut -f3)"
check '[ "$t1" = "0000001111111111111111100000" ]'                    "T1 pinned by hand: a word's whole decay is speech, its onset recoloured"
check '[ "$(grep '"'"'^T4 '"'"' "$WORK/vectors.tsv" | cut -f3 | tr -d 0)" = "" ]' "T4 pinned by hand: a single knock stays grey"

echo "=== the recording pill's pure parts (--probe-gpt-pill-model) ==="
pm() { DICTATION_GPT_PILL_STATE="$1" "$BIN" --probe-gpt-pill-model 2>/dev/null; }
pill="$(pm "$WORK/no-such-state.json")"
check 'grep -qx "clock 0.0 -> 0:00" <<<"$pill" && grep -qx "clock 83.2 -> 1:23" <<<"$pill" && grep -qx "clock 1380.0 -> 23:00" <<<"$pill"' "elapsed clock is m:ss"
check 'grep -qx "color -60 -> #5C84E3" <<<"$pill" && grep -qx "color -34 -> #0ACDD2" <<<"$pill" && grep -qx "color -18 -> #F1ED41" <<<"$pill" && grep -qx "color 0 -> #F93534" <<<"$pill"' "speech colours: the spectrum's stops, clamped at both ends"
check 'grep -qx "color -46 -> #489AE6" <<<"$pill"'                    "between two stops the colour is blended (OKLab)"
check 'grep -qx "color ambient -> #696969 clip -> #FFFFFF" <<<"$pill"' "ambient is grey whatever its level; a clipped buffer is white"
check 'grep -qx "tracker room -> false speech -> true room again -> false floor -62.0" <<<"$pill"' "room tone grey, speech 32 dB above it coloured, grey again after"
check 'grep -qx "tracker loud room -45 -> false floor -45.0; speech at -28 -> false then true" <<<"$pill"' "a loud room's floor is tracked: its tone grey, speech above it coloured from its second tick"
check 'grep -qx "tracker no buffer yet (-160) -> false floor none" <<<"$pill"' "no floor from the recorder's -160 before its first buffer"
check 'grep -qx "height at floor 0.00, floor+20 0.32, -6 dB 1.00" <<<"$pill"' "bar height measured from the floor, linear in dB (2026-11-27)"
check 'grep -qx "wait 60s/1 -> 1.8" <<<"$pill" && grep -qx "wait 600s/1 -> 9.0" <<<"$pill" && grep -qx "wait 7200s/7 -> 51.0" <<<"$pill"' "expected wait: 1 s + 0.8 s per audio minute; 17 s per batch of three chunks"
check 'grep -qx "light 1/32 T=10 -> 0.37" <<<"$pill" && grep -qx "light 27/32 T=10 -> 9.93" <<<"$pill" && grep -qx "light 30/32 T=10 -> 30.79" <<<"$pill" && grep -qx "light 31/32 T=10 -> result" <<<"$pill"' "bars light on the curve; the last two wait for the transcript"
check 'grep -qx "progress 10 T=10 -> 0.850" <<<"$pill" && grep -qx "progress 100 T=10 -> 0.950" <<<"$pill"' "85% at the expected time, never past 95%"
check 'grep -qx "stall T=1 -> 9.0 T=20 -> 50.0" <<<"$pill"'            "stalled past max(2.5 T, T + 8 s)"
check 'grep -qx "overview 1000 ticks -> 28 bars, rising=true last=1.00 slots=62" <<<"$pill"' "the overview keeps a long recording's shape in at most 64 slots"
check 'grep -qx "overview 10 ticks -> 2 of 28 bars hold the peak" <<<"$pill"' "a short recording is stretched across the bars"
# A remembered position on a screen is used; one on no screen falls back to the default.
read -r vx vy vw vh <<<"$(grep '^screens ' <<<"$pill" | awk '{print $2}' | tr ',' ' ')"
printf '{"x": %s, "y": %s}\n' "$((vx + 40))" "$((vy + 40))" > "$WORK/pill-on.json"
# A legacy "y" is the bottom-left of the 50-pt pill, so its top edge is y + 50; the 88-pt pill hangs below that edge.
check '[ "$(pm "$WORK/pill-on.json" | grep "^origin ")" = "origin $((vx + 40)),$((vy + 40 + 50 - 88))" ]' "a remembered position on a screen is reused (its top edge kept)"
check '[ "$(pm "$WORK/pill-on.json" | grep "^origin-idle ")" = "origin-idle $((vx + 40)),$((vy + 60))" ]' "the old bottom-left position becomes a top edge: the 30-pt idle pill keeps it"
check '[ "$(pm "$WORK/pill-on.json" | grep "^presence ")" = "presence always" ]' "the pill stays on screen between dictations unless told otherwise"
printf '{"x": %s, "top": %s, "presence": "dictation"}\n' "$((vx + 40))" "$((vy + 200))" > "$WORK/pill-top.json"
check '[ "$(pm "$WORK/pill-top.json" | grep "^origin ")" = "origin $((vx + 40)),$((vy + 200 - 88))" ] && [ "$(pm "$WORK/pill-top.json" | grep "^presence ")" = "presence dictation" ]' "a saved top edge places the full pill below it; presence dictation is read back"
# item 184: the spot in dictation-core's schema (pill_spot, the top-left corner, y down from the primary
# screen's top) is the same place as the older keys; a spot hanging off the right edge is pulled inside.
h0="$(grep '^primary-height ' <<<"$pill" | awk '{print $2}')"
printf '{"pill_spot": {"x": %s, "top": %s}}\n' "$((vx + 40))" "$((h0 - vy - 200))" > "$WORK/pill-spot.json"
check '[ "$(pm "$WORK/pill-spot.json" | grep "^origin ")" = "origin $((vx + 40)),$((vy + 200 - 88))" ]' "a pill_spot (y down) places the pill where the same top edge did"
printf '{"pill_spot": {"x": %s, "top": %s}}\n' "$((vx + vw - 100))" "$((h0 - vy - 200))" > "$WORK/pill-edge.json"
check '[ "$(pm "$WORK/pill-edge.json" | grep "^origin ")" = "origin $((vx + vw - 420)),$((vy + 200 - 88))" ]' "a spot hanging off the right edge is fitted inside the screen"
printf '{"x": -99999, "y": -99999}\n' > "$WORK/pill-off.json"
# Top centre is on the screen the pointer is on, so the place and the screens are taken from one read: two reads failed
# when the pointer changed screens in between (issue 660). The 420 x 88 pill hangs 10 below a visible frame's top.
off="$(pm "$WORK/pill-off.json")"
off_top_centre() { awk '/^origin /{o = $2} /^screens /{for (i = 2; i <= NF; i++) {split($i, s, ","); at[int(s[1] + s[3] / 2 - 210) "," (s[2] + s[4] - 88 - 10)] = 1}} END {exit !(o != "" && (o in at))}' <<<"$off"; }
check 'off_top_centre' "a remembered position on no screen falls back to top centre ($(grep '^origin ' <<<"$off"))"

# The DJI mic button (Karabiner -> F13, keycode 105) toggles the dictation since Typeless was retired (2026-11-26).
mic() { "$BIN" --probe-mic-button "$1" "$2" 2>&1; }
check '[ "$(mic 105 0)" = toggle ]' "the mic button's F13 press toggles the dictation"
check '[ "$(mic 105 1)" = ignore ]' "an F13 key repeat does not toggle it again"
check '[ "$(mic 58 0)" = ignore ]'  "Left Option alone is the double tap's business, not a toggle"
check '[ "$(mic 0 0)" = ignore ]'   "an ordinary key does not toggle"
check '! "$BIN" --probe-mic-button 105 >/dev/null 2>&1' "a malformed probe call exits non-zero"

# Keyterm use counting (UsageHits.swift): a scratch ledger and lists, never the real ones.
KH="$(mktemp -d)"
printf 'schema = 1\n[[keyterm]]\nterm = "Siobhan Nguyen"\nkind = "name"\n[[keyterm]]\nterm = "ClickHouse"\nkind = "term"\n[[keyterm]]\nterm = "Grafana"\nkind = "term"\n' >"$KH/k.toml"
printf 'schema = 1\n' >"$KH/empty.toml"
kh() { DICTATION_KEYTERM_HITS_FILE="$KH/hits.json" DICTATION_KEYTERMS_FILE="$KH/k.toml" DICTATION_KEYTERMS_COMMON_FILE="$KH/empty.toml" DICTATION_KEYTERMS_CONTACTS_FILE="$KH/empty.toml" "$BIN" --probe-keyterm-hits "$1"; }
kh "Siobhan Nguyen asked about ClickHouse." >/dev/null
hits="$(kh "Back to ClickHouse, and clickhouse in lower case does not count.")"
check '[ "$(jq -c "[.rows[] | {(.term): .hits}] | add" <<<"$hits")" = "{\"ClickHouse\":2,\"Siobhan Nguyen\":1,\"Grafana\":0}" ]' "keyterm use: each keyterm the delivered text contains as listed is counted; an unused one shows 0"
check '[ "$(jq -r ".fired, .entries" <<<"$hits" | tr "\n" " ")" = "2 3 " ]' "keyterm stats: 2 of 3 keyterms used"
rm -rf "$KH"

fi  # the short cases

# -- the release tier's long cases (DICTATION_TEST_LONG=1 or only) --
if [ "$LONG" != 0 ]; then
if [ -n "$FF" ]; then
  echo "=== a recording over 23 minutes is chunked, uploaded and joined ==="
  "$FF" -loglevel error -y -f lavfi -i sine=frequency=440:sample_rate=8000 -t 1500 -c:a pcm_s16le "$WORK/long.wav"   # a tone: silence stops at the gate
  start_fake fresh
  write_auth "$(jwt_exp $((now + 9 * 86400)))"
  run_cli transcribe "$WORK/long.wav"
  check '[ "$rc" = 0 ] && [ "$out" = "fresh token ok fresh token ok" ]'                           "25 min -> 2 chunks, both texts kept (they share too few words to splice)"
  check '[ "$(grep -c "\"name\":\"audio.ogg\"" "$WORK/requests.jsonl")" = 2 ]'                  "two uploads, each an Ogg chunk"
  check 'tail -1 "$WORK/stderr" | /usr/bin/jq -e ".chunks == 2 and .seams[0].label == \"fallback\"" >/dev/null' "the seam report is stderr's last line (after the bridge's log lines)"
  check '[ -z "$(ls "$DICTATION_GPT_RECORDINGS_DIR" 2>/dev/null | grep "^chunks-" || true)" ]' "the chunk files are deleted afterwards"

  echo "=== over 23 minutes, a Left Option dictation's Ogg upload is still cut into chunks ==="
  start_fake fresh
  probe_opus "$WORK/long.wav"
  check '[ "$rc" = 0 ] && [ "$(/usr/bin/jq -r .chunks <<<"$out")" = 2 ] && [ "$(grep -c "\"name\":\"audio.ogg\"" "$WORK/requests.jsonl")" = 2 ]' "over 23 minutes the WAV is still cut into Ogg chunks by ffmpeg (2 uploads)"

  echo "=== a 23-minute upload is streamed from disk, not held in memory ==="
  # 16 kHz mono WAV, 44 MB. Read into memory and copied into the body, it peaked
  # at 96 MB (2026-11-20); streamed, about 16 MB.
  "$FF" -loglevel error -y -f lavfi -i sine=frequency=440:sample_rate=16000 -t 1380 -c:a pcm_s16le "$WORK/23min.wav"
  start_fake fresh
  mkdir -p "$WORK/tmp"   # its own TMPDIR, to prove nothing is staged there
  rc=0; TMPDIR="$WORK/tmp/" DICTATION_GPT_CODEX_HOME="$WORK/codex-home" DICTATION_GPT_TRANSCRIBE_URL="http://127.0.0.1:$PORT/backend-api/transcribe" \
    /usr/bin/time -l "$BIN" gpt-dictate transcribe "$WORK/23min.wav" >/dev/null 2>"$WORK/time.err" || rc=$?
  peak="$(awk '/peak memory footprint/ {print $1}' "$WORK/time.err")"
  size="$(stat -f %z "$WORK/23min.wav")"
  check '[ -n "$peak" ] && [ "$peak" -lt $((32 * 1024 * 1024)) ]'                                 "exit $rc, peak footprint $((${peak:-0} / 1048576)) MB for a $((size / 1048576)) MB file (under 32 MB)"
  check 'grep -q "\"size\":$size" "$WORK/requests.jsonl"'                                          "the server received the whole file ($size bytes)"
  sha="$(shasum -a 256 "$WORK/23min.wav" | cut -d" " -f1)"
  check 'tail -1 "$WORK/requests.jsonl" | /usr/bin/jq -e --arg s "$sha" ".sha256 == \$s and (.contentLength | tonumber) > $size and .transferEncoding == null" >/dev/null' "its exact bytes (SHA-256), with a Content-Length and not chunked"
  check '[ -z "$(ls "$WORK/tmp")" ]'                                                               "nothing was written to TMPDIR"
else
  echo "  SKIP  ffmpeg is not installed"
fi
fi

echo
echo "gpt-dictate: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
