# The clipboard keeper

Why a delivery's clipboard is held by a single-use process, never the bridge. Pinned by `tool/test-clipboard-keeper.sh`. Moved verbatim on 2026-11-30 from the header comments of the retired Swift bridge (tag `inkwire-mac/v6.1.0`, `inkwire/Sources/inkwire/`), which the Rust shell ports rule for rule. This file is now where these rules are written down: change it with the Rust code it describes. Names in the text are the Swift's; the Rust module beside each part implements it.

## From `ClipboardKeeper.swift` (implemented in `crates/mac/src/mac/keeper.rs`)

```text
ClipboardKeeper.swift -- the user's clipboard is saved and restored by a
separate, single-use process, so the bridge never holds a copy of it.

WHY (measured 2026-11-21 with --probe-clipboard-memory, an 8K image of
132.7 MB on a private pasteboard): saving the clipboard inside the bridge
held three copies of the image (AppKit's read cache, the transfer, ours;
392 MB), peaked at 522 MB during the restore, and left 263 MB behind after
the delivery. Two of those were copies already freed that the allocator
keeps for reuse (`MALLOC_LARGE (empty)` in vmmap; malloc_zone_pressure_relief
returns nothing on macOS 26), the third the copy AppKit keeps while this
process owns the clipboard it restored, until another app copies something.
That matches the 65-163 MB jumps after snippet fires and the watchdog restart
of 2026-11-20 (29.8 -> 114.5 MB). No change inside the bridge gets back to
its resting footprint, because whichever process restores the clipboard owns
that copy. So a keeper process does it and exits after each use, which
returns everything; the restored data stays with the system's pasteboard
server (it is written, not promised, so it outlives the writer).

HOW: one idle keeper (this binary, `--clipboard-keeper`, so the same TCC
identity) is always started ahead, so a delivery pays a pipe round trip, not
a launch. Lines over its stdin / stdout:
  "save <cap>"            -> "saved <bytes> <type=bytes ...>" | "overcap <type=bytes ...>"
  "pasting <changeCount>" -> no reply: the changeCount of this delivery's own
                             paste item, sent the moment it is written
  "restore <changeCount>" -> restores iff the clipboard's changeCount is still
                             that (our paste item): "restored" | "kept: <why>"
  end of input            -> restores iff the clipboard is still at the last
                             "pasting" changeCount, so a bridge that dies
                             mid-delivery loses nothing; otherwise just exits.
                             Matching the changeCount, not just "an Inkwire
                             paste item", keeps a snippet's keeper off a hotkey
                             chain's paste item (separate queues, 2026-11-21 review).
The keeper exits after a restore, an over-cap answer, or end of input. Byte
counts only, never content. A keeper that cannot start, or does not answer a
save in time, fails the delivery closed: nothing is erased or pasted. A keeper
that is slow to RESTORE is never killed (it may have cleared the clipboard
already); it is left to finish.
```
