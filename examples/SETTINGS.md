# Your settings

The app works with no settings at all: its defaults are built in. When you want something different (your own snippets, spellings, names it should know, polish styles, hotkeys), you write only that, in plain text files in one folder the app never writes to. Updating the app never touches those files, and they never need merging with the app's.

This guide goes from the simplest setup to the most involved. Most people need only the first section.

## 1. Your settings folder

One folder per computer holds your files.

- **Where it is:** `dictation config path --plain` prints it. On the Mac and Linux it is `~/.config/dictation`; on Windows it is the app's data folder.
- **Start from an example:** `dictation config init --example snippets` copies one example file into the folder (also `custom-spelling`, `keyterms`, `polish`, `hotkeys`, `devices`, `config`). It copies once and never overwrites a file.
- **What a file holds:** only what differs from the built-in defaults. Your snippet with a built-in trigger replaces it; `enabled = false` hides a built-in one; your spellings and keyterms are added to the built-in ones. [`README.md`](./README.md) has the rules and every file's format.
- **Long lists:** put entries in a drop-in folder beside the file, such as `snippets.d/`, as many files as you like, one entry per file if you want. They are read in file-name order; a name starting with `_` is a draft and is never read.
- **One computer only:** a file ending in `.local.toml` (such as `config.local.toml`) is for this computer, and so is `hosts/<computer>.toml` (the computer's name: `dictation config path`).
- **Where a value came from:** `dictation config show --origin`. **Is everything valid:** `dictation config check` (each problem with its file, line and column).

The app reads the folder again by itself after a change. A file that does not parse, that vanishes or that is half-written keeps the settings you had; the app reports the problem and carries on.

The app keeps everything it writes itself (the sign-in, keys, records of its own) in a separate state folder, so the settings folder holds only your files.

## 2. The same settings on several computers

Choose one of these two.

### A private git repository from the starter template (recommended)

1. Open the app's **starter settings** template repository on GitHub, press **Use this template** and choose **Private**.
2. On each computer, clone it as the settings folder: `git clone YOUR-PRIVATE-REPOSITORY-URL "$(dictation config path --plain)"` (move any files already in the folder into the clone first). Or clone it anywhere and choose that folder in the app: the pill menu's **Settings folder…**, or `dictation config folder set DIR`.
3. Change files, commit and push; on the other computers, `git pull`.

You get history, review and undo for free. The template's `.gitignore` keeps per-computer files out (`*.local.toml` and the like), and its `AGENTS.md` tells coding agents how to add entries safely.

**Scripts, bots and agents** add entries with `dictation add` (for example `dictation add snippet --trigger ";;sig" --text "Best regards" --source my-laptop`). It checks the entry with the app's own rules, writes it as a new file of its own, commits only that file and pushes, retrying when another computer pushed first, so several computers and bots can add at the same time without conflicts. It answers in JSON with documented exit codes; [`README.md`](./README.md) lists them. After editing by hand, `dictation commit --source my-laptop` checks every file, commits your changes and pushes them the same way.

### A folder in your cloud drive

If you do not use git, put the settings folder in iCloud Drive, OneDrive, Google Drive or Dropbox, and choose that folder in the app (**Settings folder…**, or `dictation config folder set DIR`) on each computer.

- Choose the folder in the app; do not link it with a symbolic link (OneDrive does not sync links).
- Keep the folder downloaded on each computer ("Keep Downloaded" in iCloud Drive, "Always keep on this device" in OneDrive, Google Drive and Dropbox). A file that is not downloaded yet never empties your settings: the app keeps what it had and says so.
- When two computers change a file at the same moment, the drive keeps both, as `snippets 2.toml` or `snippets (… conflicted copy …).toml`. The app never reads such a copy; it lists it in its log and in `dictation config check`. Compare the two, keep one, delete the other.

A cloud folder has no history and no record of who changed what, so for bots that add entries, prefer the git repository.

## 3. Power users: a dotfile manager (optional)

If you already manage your dotfiles with a tool, it can place the settings folder or fill in your `*.local.toml` files and per-computer values; chezmoi works natively on macOS, Windows and Linux. You never need one: the two options above cover several computers.

## Never

- **Never fork the app's public repository for your settings.** A fork of a public repository is public, so your names, addresses and phrases would be published, and every change to an example would become a merge conflict for you. Use the template (a private copy with no history) instead.
- Never edit files inside the app's installation: an update replaces them. Your folder is the only place for your settings.
- Never put passwords or keys in settings files.
