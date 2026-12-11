#!/usr/bin/env bash
# test-voice-send -- the "thank you means send" decision, through the SHIPPED
# matcher and verdict (`--probe-voice-send-match`, VoiceSend.swift).
#
# WHAT IS UNDER TEST
#   - Every thank-you form the operator might close with, in English and
#     Chinese, as a transcript writes it: final sentence, own line,
#     trailing punctuation and emoji, with a vocative ("thank you, Claude").
#   - What must NOT send: thanks mid-text (202 of the operator's last 3,000
#     dictations), causal "thanks to the fix", thankful / Thanksgiving, an empty
#     transcript, a dictation not started with the mic button, and mode off.
# The phrasings come from the operator's own dictations (2026-10-07 survey),
# reworded so no private text is stored here.
# Run: bash tool/test-voice-send.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "$ROOT/tool/lib/inkwire-bin.sh"
. "$ROOT/tool/lib/test-scratch.sh" # the binary writes only into this run's scratch folders, never the live bridge's
inkwire_bin_resolve "$ROOT" || exit 1

PASS=0; FAIL=0

check() { # WANT(send|none) DESCRIPTION TEXT [probe flags...]
  local want="$1" desc="$2" text="$3"; shift 3
  local out rc=0
  out="$(printf '%s' "$text" | "$BIN" --probe-voice-send-match "$@" 2>/dev/null)" || rc=$?
  local got=none; [ "$rc" -eq 0 ] && got=send
  if [ "$got" = "$want" ]; then
    PASS=$((PASS + 1)); printf '  PASS  %-5s %s\n' "$want" "$desc"
  else
    FAIL=$((FAIL + 1)); printf '  FAIL  want=%s got=%s  %s  [%s]\n' "$want" "$got" "$desc" "$out"
  fi
}

echo "== sends: a closing thank-you =="
check send "bare Thank you."                 'Please rerun the tests and push. Thank you.'
check send "own line after a paragraph"      $'Here is the plan.\n\n1. Build it.\n2. Ship it.\n\nThank you.'
check send "Thanks!"                         'Looks good to me. Thanks!'
check send "thank you very much"             'That fixed it. Thank you very much.'
check send "thanks a lot, no final stop"     'Merged it already, thanks a lot'
check send "please and thank you"            'Can you make it shorter, please and thank you.'
check send "thanks inside the last sentence" 'Checked it, it works, thanks.'
check send "vocative after thanks"           'All done for today. Thank you, Claude.'
check send "trailing emoji"                  'See you tomorrow. Thanks 🙏'
check send "thank u"                         'ok got it thank u'
check send "thx"                             'Sent the file, thx.'
check send "many thanks"                     'Received. Many thanks!'
check send "thanks to you (gratitude)"       'It only worked thanks to you.'
check send "Chinese 谢谢"                    '好的，我看看。谢谢。'
check send "Chinese 谢谢你啊"                '明白了。谢谢你啊'
check send "Chinese 多谢"                    '收到，多谢！'
check send "Chinese 感谢 own line"           $'方案如下。\n感谢'
check send "route sway"                      'Run it again. Thank you.' --route sway
check send "route vnc"                       'Run it again. Thank you.' --route vnc
check send "mode live"      'Run it again. Thank you.' --mode live

echo "== does not send =="
check none "thanks only mid-text"            'Thanks for the update. Now please rerun the tests.'
check none "thanks in an earlier paragraph"  $'Thank you for this.\n\nNext, look at the logs.'
check none "causal thanks to"                'It works now thanks to the new driver.'
check none "thankful"                        'I am thankful it finally works'
check none "Thanksgiving"                    'We meet after Thanksgiving'
check none "no thanks at all"                'Please rerun the tests and push.'
check none "empty transcript"                ''
check none "only punctuation"                ' ... '
check none "not started with the mic button" 'Run it again. Thank you.' --mic no
check none "mode off"                        'Run it again. Thank you.' --mode off

echo "== quotations never count =="
check none "quoted thank you closes the text"  'The sign on the door said "Thank you."'
check none "curly-quoted thank you"            'Her last message was just “thank you.”'
check none "CJK corner quotes"                 '他回复了「谢谢」'
check none "unclosed quote to the end"         'Type this exactly: "Thanks for waiting'
check send "quote earlier, real thanks after"  'He said "thanks" to everyone. Thank you.'
check send "apostrophes are not quotes"        "It's done, it's merged. Thanks!"

scrub() { # WANT(<exact delivered text>|KEEP) DESCRIPTION TEXT
  local want="$1" desc="$2" text="$3" out rc=0 got
  out="$(printf '%s' "$text" | "$BIN" --probe-voice-send-match 2>/dev/null; printf '|')" || rc=$?
  out="${out%|}"
  case "$(printf '%s' "$out" | sed -n 2p)" in
    scrub=keep) got=KEEP ;;
    scrub=yes)  got="$(printf '%s' "$out" | sed '1,2d'; printf '|')"; got="${got%|}" ;;
    *)          got="<no send: $(printf '%s' "$out" | head -1)>" ;;
  esac
  if [ "$got" = "$want" ]; then
    PASS=$((PASS + 1)); printf '  PASS  scrub %s\n' "$desc"
  else
    FAIL=$((FAIL + 1)); printf '  FAIL  scrub %s\n        want: %q\n        got:  %q\n' "$desc" "$want" "$got"
  fi
}

echo "== scrubbing: pure courtesy is removed, content is never cut =="
scrub 'Please rerun the tests and push. '   "bare closing sentence"      'Please rerun the tests and push. Thank you.'
scrub $'Here is the plan.\n\n1. Build it.\n2. Ship it. ' "own line after a list" $'Here is the plan.\n\n1. Build it.\n2. Ship it.\n\nThank you.'
scrub 'Looks good to me. '                  "Thanks!"                     'Looks good to me. Thanks!'
scrub 'That fixed it. '                     "thank you very much"         'That fixed it. Thank you very much.'
scrub 'Merged it already '                  "clause, no final stop"       'Merged it already, thanks a lot'
scrub 'Can you make it shorter. '           "please and thank you clause" 'Can you make it shorter, please and thank you.'
scrub 'Checked it, it works. '              "closing clause keeps the stop" 'Checked it, it works, thanks.'
scrub 'All done for today. '                "vocative name"               'All done for today. Thank you, Claude.'
scrub 'See you tomorrow. '                  "trailing emoji"              'See you tomorrow. Thanks 🙏'
scrub 'Received. '                          "many thanks"                 'Received. Many thanks!'
scrub "He said \"thanks\" to everyone. "    "quoted thanks stays"         'He said "thanks" to everyone. Thank you.'
scrub ''                                   "only a thank you"            'Thank you.'
scrub 'Thanks, that is it. '                "last of two thanks"          'Thanks, that is it, thank you.'
scrub '好的，我看看。 '                     "谢谢 sentence"               '好的，我看看。谢谢。'
scrub '明白了。 '                           "谢谢你啊"                    '明白了。谢谢你啊'
scrub '收到！ '                             "多谢 clause"                 '收到，多谢！'
scrub KEEP "content before thanks"         'ok got it thank u'
scrub KEEP "thanks to you carries content" 'It only worked thanks to you.'
scrub KEEP "long tail after thanks"        'Thanks for going the extra mile to help with this.'

echo
echo "=== RESULT: $PASS pass, $FAIL fail ==="
[ "$FAIL" -eq 0 ]
