# snippets.toml's schema and Apple's Text Replacement rules

The schema reference of `snippets.toml` and the one validator for `apple = true` entries. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `SnippetSource.swift` (implemented in `crates/mac/src/snippet_source.rs`)

```text
SnippetSource.swift -- the snippet SSoT: parse, validate and emit snippets.toml.

WHY THIS EXISTS
Text snippets used to live in two places nobody could diff: BetterTouchTool's
CoreData store (184 key sequences) and Apple's Text Replacements (174 entries,
iCloud-synced to the iPhone). One TOML file in this repo replaces both as the
source of truth (operator decision 2026-10-29, plain text in the private repo):
  - the bridge's expander reads it (the sway mirror, and the Mac in shadow);
  - `dictation snippets apply` pushes the entries marked `apple = true` into
    Apple's Text Replacements, which iCloud carries to iPhone/iPad
    (AppleTextReplacements.swift).

SCHEMA (version 1)
  schema = 1
  trigger_prefix = "$"   # optional, top-level: every trigger the person writes must
                         # start with it (dictation-core trigger_prefix; config check,
                         # snippets lint|check|write, add and commit refuse one that
                         # does not; a write that leaves it out keeps the file's)
  trigger_prefix_exempt = ["@"]  # optional, beside it: a trigger that contains any of
                         # these needs no prefix ("@c", "it@"); same paths, same keeping
  [[snippet]]
  trigger = "$sell"      # the characters typed; unique across the file
  text    = '''...'''    # plain text -- OR one or more [[snippet.step]] tables
  apple   = true         # also an Apple Text Replacement: plain text only, and
                         # only what Apple's own pane accepts (text <= 2000
                         # UTF-16 units; trigger >= 2 chars, no spaces, CJK,
                         # emoji, not equal to the text): AppleTextReplacementRules
  expand  = false        # Apple only: the bridge's expander ignores it (default true)
  match   = "word"       # "word": only as a whole word, fires on the next
                         # boundary character (Apple's rule); "immediate": fires
                         # on the last trigger character (BTT's rule).
                         # Default: "word" when apple = true, else "immediate".
  quiet   = 0.3          # immediate only: wait this long for a further key
                         # (lets "git" and "git-" coexist); default 0
  erase   = 3            # characters to delete before delivering; default the
                         # trigger's length. Kept only where BTT used another value.
  origin  = "apple"      # provenance: apple / btt:<uuid8> / apple+btt:<uuid8>;
                         # was-btt:<uuid8> = imported from BTT, since renamed
                         # (BTT no longer expands it, so the bridge does)

  [mac]                  # optional: where the Mac expander may type (live)
  apps = ["com.mitchellh.ghostty"]   # bundle ids; Apple handles Cocoa apps
  skip_origins = ["btt"] # stand down for snippets another engine expands
  elsewhere = "non-apple" # in every OTHER app, expand the snippets Apple does
                         # not carry (apple = false); "none" (default): stand down
  [[snippet.step]]       # rich snippets, in order, each exactly one of:
  paste = "..."          #   bracketed/clipboard paste
  type  = "..."          #   typed keystroke by keystroke
  delay = 0.3            #   seconds, <= 5
  key   = "Shift+Tab"    #   Return Tab space BackSpace Delete Escape arrows
                         #   Home End F1-F12, optionally with "Shift+"

PRIVACY. Snippet text carries emails, phone numbers and internal prompts. It
is in this private repo by decision, but it is still never LOGGED: logs and
probes name a snippet by `id` (sha256 of the trigger, 8 hex), and print
lengths and hash prefixes, never text.
```

## From `AppleTextReplacements.swift` (implemented in `crates/mac/src/snippet_source.rs (rules`, `planner)`, `crates/mac/src/mac/apple_tr.rs (the store)`)

```text
AppleTextReplacements.swift -- reconcile snippets.toml into Apple's Text
Replacements, which iCloud carries to iPhone/iPad.

HOW APPLE STORES THEM (macOS 15+, measured on 26.x, 2026-10-28)
  ~/Library/KeyboardServices/TextReplacements.db is a CoreData SQLite store
  (table ZTEXTREPLACEMENTENTRY: ZSHORTCUT, ZPHRASE, ZWASDELETED,
  ZNEEDSSAVETOCLOUD, ZREMOTERECORDINFO = the CloudKit record once synced).
  keyboardservicesd owns it and syncs it with CloudKit.

READ the database directly, read-only. The daemon's own query
(`queryTextReplacementsWithCallback:`) returns ZERO entries to an
unentitled caller (measured: 0 against 174 rows), and the MIT
gjeffrey/Replacements app falls back to the same read for the same reason.

WRITE only through the daemon: `_KSTextReplacementClientStore`
`addEntries:removeEntries:withCompletionHandler:` and
`modifyEntry:toEntry:withCompletionHandler:` (private KeyboardServices.framework,
the calls System Settings and gjeffrey/Replacements use). Measured here: an
added entry is in the database at once and has a CloudKit record within 10 s;
a removal empties it the same way. NEVER write the SQLite file (CoreData store
behind a syncing daemon) and NEVER restart keyboardservicesd: a restart
re-pulls CloudKit and can overwrite local changes with stale ones
(gesm1s/txtmanager's README, from experience).

THE REPLY IS NOT EVIDENCE. The completion handler reports
"KSTextReplacementErrorDomain error 0" for writes that succeeded. Every write
is judged by reading the database back, never by the reply.

THREE-WAY PLAN. A two-way diff cannot tell "edited on the iPhone" from "edited
in the TOML". The base -- the phrase digest of every shortcut as last applied,
kept in the state directory (digests only, no text) -- can:
  TOML changed, Apple == base  -> push the TOML's version
  Apple changed, TOML == base  -> DRIFT: propose the edit back into the TOML,
                                  never overwrite it (operator decision 2026-10-29)
  both changed / no base       -> CONFLICT: reported, untouched
  only in Apple, never applied -> APPLE-ONLY: proposed for import
```
