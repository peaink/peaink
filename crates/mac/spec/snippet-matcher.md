# The snippet matcher's rules

What fires a snippet: immediate and word triggers, the quiet period, longest match, word boundaries. Pinned by `tool/test-recognizer.sh` and `tool/fixtures/matcher/`. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `SnippetRecognizer.swift` (implemented in `crates/mac/src/recognizer.rs`, `crates/mac/src/mac/tap.rs`)

```text
SnippetRecognizer.swift -- the snippet expander's keyboard tap, character
matcher and fire gates (sway mirror and Mac).

WHERE THIS SITS
  HID stream -> [SnippetKeyTap] -> firewall -> synergy-core -> ...
                                   session point: [LocalEvidenceTap] (tail)
synergy-core deletes every key event while the pointer is on sway (it
forwards them), so no Mac-side expander sees those keys. SnippetKeyTap is
head-inserted like the firewall, and re-inserted with it whenever
synergy-core restarts in front of us. The same tap feeds the Mac expander
while the pointer is on the Mac.

IT NEVER CONSUMES A KEY. The trigger letters reach the app; a fire erases them
(sway: in-band Deletes through Synergy) and then delivers. Listen-and-pass
`.defaultTap`s rather than `.listenOnly`: listen-only taps need the separate
Input Monitoring grant, while this binary already holds Accessibility.

CHARACTERS, NOT KEYCODES (2026-10-29). The table comes from snippets.toml,
whose triggers are text ("$sell", "`AskUserQuestion`"). Each keyDown is
translated with the current keyboard layout (UCKeyTranslate, cached and
refreshed when the input source changes -- nothing is looked up per key), so
Shift held across several capitals types what it types. The BTT-era
recognizer matched keycodes and counted a Shift press as a key; that rule
died with the BTT source.

MATCH SEMANTICS (pinned by tool/fixtures/matcher/*, via --probe-recognize):
  immediate  fires when the typed text ENDS with the trigger (BTT's rule);
             `quiet` > 0 waits that long for another key, which cancels, so
             "git" and "git-" coexist; the longest match wins.
  word       fires on the next boundary character (space or . , ; : ! ?)
             when the trigger is a whole word: what precedes it is the start
             of the ring or a non-alphanumeric character (Apple's rule; a
             trigger beginning with a symbol is always whole, see symbol). The
             boundary is erased with the trigger and typed again after the
             text. Return and Tab never fire a word trigger: by the time we
             fire, a Return has already reached the app (in a TUI it has
             submitted), and no erase can undo that.
  BackSpace  removes the last character from the ring (Espanso's rule).
  symbol     a word trigger that begins with a symbol ($am, @c) needs no
             word start: the symbol marks its own. It fires right after a
             letter (`jane@c ` -> an address; Apple's Text Replacement does
             the same, measured in TextEdit 2026-11-01 for `x@c` and `a$sell`)
             and where the position is unknown: Escape or Ctrl+C right before
             `$am ` no longer swallows it (2026-10-30, `@c` in Claude Code).
  resets     what follows a reset counts as a WORD START after Return/Tab, a
             mouse click, an app or input-source switch, a table reload and
             startup (clicking into a terminal and typing `$sell ` must
             expand -- the smoke test caught the opposite, 2026-10-29); it is
             UNKNOWN after arrows, Escape, forward Delete, F-keys, a chord
             with Cmd/Ctrl/Option, autorepeat or an untranslatable key, where
             the cursor is likely mid-text. A letter word trigger typed there
             is reported as fireIfWordStart: on the Mac, delivery reads the
             focused field through Accessibility and fires only if the
             character before the trigger is a separator or the field's
             start (2026-11-11: `auq ` after clearing the field with a held
             BackSpace or Cmd+A Delete was dropped until the next click);
             where the field cannot be read (terminals) and on sway it stays
             unfired, logged `start unknown ... the field says ...`.
  after a fire the ring starts fresh, and the bridge's own delivery keys
             reset it to a word start when the delivered text ends with a
             separator (SnippetFire.endsAtWordStart), else to unknown: a
             word trigger used twice in a row fires both times.

PRIVACY. Keylogger-shaped, so: the ring is fed only while a mode for the
current context is not off (sway: pointer remote; Mac: pointer local and no
input method such as Pinyin active), holds the last 48 characters in memory,
and is zeroed on every reset. Characters and snippet text are never logged: a
fire logs the snippet's id.
```
