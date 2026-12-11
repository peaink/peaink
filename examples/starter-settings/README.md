# My dictation settings

This repository holds your own settings for the dictation app: snippets, custom spellings, keyterms, polish styles, hotkeys, device buttons and the app's settings. The app works with none of them; every file here holds only what you want different from its built-in defaults. Updates to the app never touch these files, and these files never need to merge with the app's.

## Start

1. On GitHub, press **Use this template** and choose **Private**. Never fork the app's public repository for your settings: a fork of a public repository is public, and your names, addresses and phrases would be published.
2. Clone your new repository as the app's settings folder. `dictation config path --plain` prints where that folder is on this computer (on the Mac and Linux, `~/.config/dictation`). If the folder already has files, move them into the clone first.

   ```sh
   git clone YOUR-PRIVATE-REPOSITORY-URL "$(dictation config path --plain)"
   ```

   Or clone it anywhere and point the app at it: the pill menu's **Settings folder…**, or `dictation config folder set ~/my-dictation-settings`.
3. Run `dictation config check`. It reports every problem with its file, line and column, and changes nothing.

Do the same on each computer. To get another computer's changes, `git pull` in the folder; the app reloads by itself.

## What goes where

| File or folder | What it holds |
| --- | --- |
| `config.toml` | The app's own settings. Every key is optional; `[pill] placement` says where the pill lives (`front`, `behind` or `tray`). |
| `snippets.toml`, `custom-spelling.toml`, `keyterms.toml`, `polish.toml`, `hotkeys.toml`, `devices.toml` | One file per customization, layered over the built-in entries (`devices.toml`: turn a catalogued device profile off or change its action, by its id). |
| `snippets.d/`, `custom-spelling.d/`, `keyterms.d/`, `polish.d/`, `hotkeys.d/`, `devices.d/` | Drop-in folders: every `*.toml` inside is read in file-name order, one entry per file if you like. `dictation add` writes here. Names starting with `_` are drafts and are never read. |
| `hosts/<computer>.toml` | Settings for one computer only (its name: `dictation config path`). Config keys at the top, a customization's entries in its table, such as `[snippets]` or `[hotkeys]`. See `hosts/example-laptop.toml`. |
| `*.local.toml` | This computer only, never committed (`.gitignore`): `config.local.toml`, `snippets.local.toml` and so on. |

The layers, lowest first: built-in, the file, its drop-in folder, `hosts/<computer>.toml`, `hosts/<computer>.d/`, the `.local.toml` file. A later layer wins. `dictation config show --origin` prints every value with the file it came from.

## Adding entries

By hand: edit the files. From a script, a bot or a coding agent: `dictation add`, which checks the entry, writes it as a file of its own, commits it and pushes (see `AGENTS.md`).

```sh
dictation add snippet --trigger ";;sig" --text "Best regards, Alex" --source my-laptop
dictation add spelling --replace "Example Corp" --heard "example core" --source my-laptop
```

After editing by hand, `dictation commit --source my-laptop` checks every file, commits your changes and pushes them.

To hold every snippet trigger to one prefix, set `trigger_prefix = "$"` (any string) at the top of `snippets.toml`. Then `dictation config check`, `dictation add`, `dictation commit` and the Snippets editor refuse a trigger that does not start with it. To let some go without it, list strings in `trigger_prefix_exempt = ["@"]`: a trigger containing any of them needs no prefix. Unset, there is no rule.

## Without git

Put the folder in a cloud drive (iCloud Drive, OneDrive, Google Drive, Dropbox) and choose it in the app (**Settings folder…**). Choose it in the app rather than with a symbolic link, and keep the folder downloaded on each computer. The app reports sync-conflict copies (`snippets 2.toml`, `snippets (conflicted copy …).toml`) and never reads them.

## With a dotfile manager

If you already use one (chezmoi works on macOS, Windows and Linux), it can place this folder or fill in your `*.local.toml` files. You do not need one.
