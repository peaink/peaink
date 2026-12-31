# Instructions for coding agents

This repository is a person's private settings for the dictation app. Follow these rules.

## Add entries with `dictation add`, never by editing shared files

`dictation add` validates the entry with the app's own rules, writes it as a new file of its own (`<kind>.d/<ULID>-<source>.toml`), commits only that file and pushes, retrying when another computer pushed first. Two writers never touch the same file, so there are no merge conflicts.

```sh
dictation add snippet  --trigger ";;sig" --text "Best regards, Alex" --source my-agent
dictation add spelling --replace "Example Corp" --heard "example core" --heard "example court" --source my-agent
dictation add keyterm  --term "Alex Example" --kind name --source my-agent
dictation add polish-style --id brief --name "Brief" --prompt-file brief.txt --source my-agent
dictation add hotkey   --id notes --keys "ctrl+alt+shift+n" --run open --run -a --run Notes --host this --source my-agent
dictation add snippet  --entry '{"trigger": ";;addr", "text": "1 Example Street"}' --source my-agent
```

- `--source` is required and names you (letters, digits, `-`): it goes in the file name and the commit's `Added-By:` trailer.
- No app needs to be running: `dictation --config-dir PATH-TO-THIS-CLONE add …` works on macOS, Windows and Linux.
- `dictation add <kind> --schema` prints the entry's JSON Schema; send only the fields it lists.
- If `snippets.toml` sets `trigger_prefix`, every snippet trigger must start with it, unless it contains a string listed in `trigger_prefix_exempt` (for example `["@"]`); `dictation add snippet` refuses one that does neither (exit 2).
- `--dry-run` checks the entry and prints the file without writing it.
- `--host this` writes an entry for this computer only (`hosts/<computer>.d/`).
- The answer is one JSON object on stdout: `ok`, `file`, `relative`, `git.committed`, `git.pushed`, `git.reason`, `problems`.

| Exit code | Meaning | What to do |
| --- | --- | --- |
| 0 | Written (and committed and pushed when this is a git clone with an upstream) | Nothing |
| 2 | Refused: a schema problem, or the key is already defined | Read `problems`; never retry unchanged |
| 64 | Usage (also: no `--source`) | Fix the command |
| 73 | The target file exists | Run it again (a new file name) |
| 74 | Could not write | Report it |
| 75 | Written, not pushed yet; `git.committed` says whether it is committed (another program held git) | Nothing is lost: the next `dictation add` or `dictation commit` commits and pushes it |
| 78 | A git rebase or merge is under way | Leave it to the person |

## Never

- Never edit or delete a file you did not create, and never rewrite history.
- Never commit `*.local.toml`, `keyterms-contacts.toml` or any file `.gitignore` lists: they belong to one computer.
- Never put passwords, tokens or keys in these files.
- Never fork the app's public repository for settings.

## After a change by hand

Run `dictation config check` (exit 0 means every file parses; problems come with file, line and column) and `dictation config show --origin` to see where each value comes from. Then `dictation commit --source NAME` commits every change as one `edit(...)` commit with an `Edited-By:` trailer and pushes it; it refuses while any file does not load. `dictation add` and `dictation commit` push only add and edit commits, so commit the person's other work yourself, or leave it to them.
