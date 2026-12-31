# examples/

Each file here is two things at once: an example a person can copy, and the app's **built-in default**. dictation-core compiles these exact bytes in with `include_str!` ([`../crates/core/src/layers.rs`](../crates/core/src/layers.rs) `builtin`), so the examples shipped and the defaults the app runs on cannot differ (owner's decision, 2026-12-01). Content is neutral only: `example.com` addresses, `555-01xx` numbers, fictional names, no personal data. The public-repository gate scans this folder.

| File                                             | What it is                                                                                                                                                                                          | Built-in behaviour                                      |
| ------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| [`config.toml`](./config.toml)                   | The settings folder's own settings: `[builtin]` (add the built-in entries under your file, per customization), `[files]` (where each file is) and `[pill] placement` (where the pill lives). Windows keeps its settings keys in the same file. | Every key optional; the values shown are the defaults.  |
| [`snippets.toml`](./snippets.toml)               | Text snippets and the Mac expander's `[mac]` policy.                                                                                                                                                | Three harmless snippets (`;;shrug`, `;;mail`, `;;sig`). |
| [`custom-spelling.toml`](./custom-spelling.toml) | Phrases a speech engine mishears, and what to write instead.                                                                                                                                        | Three common spellings (GitHub, JavaScript, macOS).     |
| [`keyterms.toml`](./keyterms.toml)               | Names and terms a dictation is pulled toward.                                                                                                                                                       | Empty: nothing is biased until you add your own.        |
| [`polish.toml`](./polish.toml)                   | The polish styles: shared rules, templates, models.                                                                                                                                                 | The full set of styles, so a fresh install polishes.    |
| [`hotkeys.toml`](./hotkeys.toml)                 | Global hotkeys that run a command (the Mac).                                                                                                                                                        | One example, disabled: nothing is registered.           |
| [`devices.toml`](./devices.toml)                 | Device profiles: the public, reviewed catalog of USB devices whose button runs a dictation action (the DJI Mic Mini 2S receiver's Link button first). The Linux packages build their udev hwdb remap from it (`release/device-hwdb.ts`). Every profile is off until your `devices.toml` turns it on with one line, the same on every system: `device = [{ id = "dji-mic-mini-2s", enabled = true }]` (add `action = "start"` inside the braces to change what its button does). The trackpad's three-finger click (macOS) is a profile too: `device = [{ id = "trackpad-three-finger-click", enabled = true, hotkey = "<entry id>" }]` presses one of your hotkeys; several profiles on go in one list. | Every catalog profile is off. |
| [`starter-settings/`](./starter-settings/README.md) | The public **starter settings** template: what a person gets from "Use this template" (Private) and clones as the settings folder. Examples only (every value commented out), an `AGENTS.md` for coding agents (entries only through `dictation add`), JSON Schemas of every entry, and `gitignore` (installed as `.gitignore` when the template repository is made, with the peaink push; no public repository exists before that). `tool/test-starter-settings.sh` proves it. | Not read by the app. |

**For people using the app, start with [`SETTINGS.md`](./SETTINGS.md):** your settings folder first, then a private repository from the starter template or a cloud-drive folder for several computers, a dotfile manager only if you already use one, and never a fork. This page is the reference.

## Where your own files go

In the app's settings folder. `dictation config path` prints it as JSON with who chose it; `dictation config path --plain` prints the folder alone. The default is `~/.config/dictation` on the Mac and Linux and the app's data folder on Windows. A missing file means the built-in defaults, never an error.

To keep your settings somewhere else, choose the folder once. The pill menu's **Settings folder…** opens the system's folder picker, stores the choice and restarts the app on it. `dictation config folder set DIR` does the same from a terminal and takes effect at the next start; `dictation config folder reset` goes back to the default. The choice is kept in the app's own state folder, never in the settings folder. `DICTATION_CONFIG_DIR` is the one environment variable that overrides both (for a launcher, a test or a scratch copy). A chosen folder that is not there yet, such as a cloud drive that mounts after login, stays the settings folder: the app runs on what it last read (the built-in defaults at a start) and reads the folder again once it appears, and nothing falls back to the default folder.

**In a cloud drive** (iCloud Drive, OneDrive, Google Drive, Dropbox, Syncthing), choose the folder in the app; do not link it with a symbolic link, which OneDrive does not sync. The app never crashes on a cloud folder and never drops the settings it has:

- A file the drive has not downloaded yet is reported and the last good settings stay (iCloud Drive's hidden placeholder counts as "not here yet", never as "empty"). An online-only file downloads when read; offline, the last good settings stay. `dictation config check` warns about such files: mark the folder "Always keep on this device" (OneDrive, Google Drive, Dropbox) or "Keep Downloaded" (iCloud Drive).
- A sync-conflict copy (`x.sync-conflict-…toml`, `x (… conflicted copy …).toml`, `x 2.toml`, `x (1).toml`, `x-<COMPUTER>.toml`) is never read as a setting. The app logs each one and `dictation config check` lists it under `sync`: compare the two, keep one, delete the other.
- A file that vanishes (deleted, or the drive not mounted) keeps the settings in force, as a half-written or broken file already does.

**Only your files are in it.** The app keeps everything it writes itself in its own state folder (`dictation config path` names it under `state`): the ChatGPT sign-in, keys, `config adopt`'s record, the settings-folder choice, the picked polish style, the pill's position and the record of registered hotkeys. Builds before 2026-12-02 wrote some of these into the settings folder; the app moves exactly those names to the state folder at its next start (`dictation config state --apply` does it by hand, `--revert` puts them back for a rollback to an older build) and never touches any other file. So a settings folder that is a git clone shows only the files you wrote. Files you or a deploy script write for one computer only, such as the Mac's switch files (`gpt-dictate`, `voice-send`, `snippets-mac`, `snippets-sway`) and a generated `keyterms-contacts.toml`, are yours: keep them out of a shared repository with its `.gitignore`.

## Layers: one precedence chain

Each customization is built from these layers, lowest first; a later layer wins (a keyed entry, a union entry with the same key, a heard phrase, a scalar, a table's field):

1. The built-in defaults (these examples), unless `config.toml` `[builtin]` turns a customization's off.
2. The file in the settings folder (`snippets.toml`, `custom-spelling.toml`, `keyterms.toml`, `polish.toml`, `hotkeys.toml`; `config.toml` `[files]` may move it).
3. Its drop-in folder: every `*.toml` in `snippets.d/`, `custom-spelling.d/`, `keyterms.d/`, `polish.d/` or `hotkeys.d/`, in file-name order. One entry per file is fine, so several people or bots can add entries without ever editing the same file (`dictation add` writes them). Names starting with `.` or `_` are skipped, so `_draft.toml` is never read.
4. This computer's overlay `hosts/<computer>.toml` (`dictation config path` prints the computer's name): config keys at its top, a customization's entries in its table, for example `[snippets]` with `[[snippets.snippet]]` entries, or `[hotkeys]`.
5. That overlay's drop-in folder `hosts/<computer>.d/`.
6. The untracked local file: `config.local.toml`, `snippets.local.toml` and so on, for this computer only (the starter template's `.gitignore` keeps `*.local.toml` out of git).
7. An environment variable: `DICTATION_SNIPPETS_FILE` and the others replace the whole list with one file (tests and scratch copies); `DICTATION_CONFIG_DIR` moves the folder.

`config.toml` itself follows layers 4 to 6 (`hosts/<computer>.toml`, its drop-ins, `config.local.toml`). Keyterms read `keyterms-common.toml` before `keyterms.toml` and a generated `keyterms-contacts.toml` just before the local file. `dictation config show --origin` prints every effective value with the file it came from (`built-in` for a default); `--json` adds the chain itself.

## Adding entries from a script, a bot or a coding agent: `dictation add`

`dictation add <snippet|spelling|keyterm|polish-style|hotkey>` adds one entry as a file of its own, `<kind>.d/<ULID>-<source>.toml` (`hosts/<computer>.d/` with `--host NAME`, or `--host this`). It checks the entry against the kind's schema (`dictation add <kind> --schema` prints it as JSON Schema) and the app's own parser over every layer, and refuses a key that is already defined (`--allow-override` adds it anyway; the new file then wins). When the settings folder is a git clone it commits that one file (`add(snippet): ;;sig`, trailer `Added-By: <source>`) and pushes, pulling with rebase and retrying with backoff when another computer pushed first; it never pushes a commit of yours that is not an add commit. `--source NAME` is required: every entry names its writer. A pull meets uncommitted edits (the Snippets editor saves into the same clone) by stashing them and putting them back. It prints one JSON object (`ok`, `file`, `relative`, `git.committed`, `git.pushed`, `problems`) and exits 0 when written, 2 when refused, 64 without `--source`, 75 when written but not pushed yet, or not committed yet because another program held git (nothing is lost: the next `dictation add` or `dictation commit` commits and pushes it), 78 while a rebase or merge is under way. It works with no app running and nothing but a clone: `dictation --config-dir CLONE add …` on any of the three systems.

Your own edits reach the other computers through `dictation commit --source NAME`: it checks that every customization still loads, commits your changes to the settings files (any other file in the folder is listed as skipped, never committed) as one `edit(<kinds>)` commit with an `Edited-By:` trailer and pushes the same way. The Snippets editor marks its own commits so and calls it after each save. `add` and `commit` push only add and edit commits, never anything else of yours.

```sh
dictation add snippet --trigger ";;sig" --text "Best regards, Alex" --source my-laptop
dictation add spelling --replace "Example Corp" --heard "example core" --heard "example court" --source my-laptop
dictation add keyterm --term "Alex Example" --kind name --source my-laptop
dictation add polish-style --id brief --name "Brief" --prompt-file brief.txt --source my-laptop
dictation add hotkey --id notes --keys "ctrl+alt+shift+n" --run open --run -a --run Notes --host this --source my-laptop
dictation add snippet --entry '{"trigger": ";;addr", "text": "1 Example Street"}' --source term-keeper
```

Your file holds only what differs:

- **Snippets, polish templates and models, hotkeys** are keyed (trigger, id): your entry replaces the built-in one, a new key adds one, and `enabled = false` hides a built-in one (hotkeys keep their own `enabled`).
- **Device profiles** are keyed by `id`, field by field: an entry with a catalog profile's id changes only the fields it sets (`enabled = false` turns it off, `action = "start"` remaps it); a new id is a new profile with every field.
- **Custom spellings and keyterms** are a union: your entries are added, one with the same key as a built-in one replaces it, and `remove = ["..."]` drops built-in ones.
- **Scalars and `[table]` fields** (polish's `default_template`, snippets' `[mac]`) replace the built-in value one by one.
- **`trigger_prefix`** at the top of `snippets.toml` (or any snippets layer; a later layer's wins) holds every snippet trigger you write to that prefix, `trigger_prefix = "$"` for example. `dictation config check` and `dictation commit` report a trigger without it, on every system, and `dictation add snippet` and the Snippets editor refuse one before writing. The built-in examples are not checked (turn them off with `[builtin] snippets = false`), and the expander never refuses a snippet already written. Unset, there is no rule. Beside it, `trigger_prefix_exempt = ["@"]` (a list of strings) lets a trigger that contains any of them go without the prefix (`@c`, `it@`); alone it does nothing. A word trigger that starts with a symbol (`$sell`) marks its own start, so it fires after a space, at the start of a line, or right after another character.
- **`[builtin] <kind> = false`** in `config.toml` makes your file the whole list. A file named by an environment override (`DICTATION_SNIPPETS_FILE` and the others) is always the whole list.

Unknown keys are reported and ignored. A file that does not parse keeps the last good settings and is reported as `file:line:column`. Every file carries `schema = 1` (`version` is read as its alias); a newer version is refused with a message, and older ones would be migrated in memory only.

## Keys on each system

The app listens for its own keys: start and stop a dictation, end it raw, pick a polish style, and on the Mac read the selection aloud or stop reading. What else a key should do (open an app, run a script) belongs to the system's own tools: Karabiner-Elements or System Settings on the Mac, AutoHotkey or a shortcut on Windows, the desktop's keyboard settings on Linux.

| System | How the app's keys are set | When a key is already taken |
| ------ | -------------------------- | --------------------------- |
| macOS | Left Option twice starts and stops a dictation (read from the keyboard, never claimed). `hotkeys.toml` in the settings folder adds global hotkeys, registered as system hotkeys. | Each chord another app holds is logged as `FAILED` and listed in `~/.local/state/dictation/hotkeys-registered.json` under `failed`; the rest register. A chord used twice in the file is refused (`dictation hotkeys lint`). |
| Windows | `hotkey` in `config.toml`: `auto` (the Copilot key and a Right Ctrl double tap), `copilot`, `rctrl`, `ralt`, `menu`, `scrolllock`, `pause`, or a chord such as `ctrl+alt+d`; several joined with commas. Double taps and single keys are read from the keyboard hook. | A chord is registered with the system; when another program holds it the log says `RegisterHotKey failed: the chord is taken`. The idle style keys (Ctrl+Alt+digit) skip each digit another program holds, and the log names them. |
| Linux, X11 | Alt twice (Left: polished, Right: as spoken), read from the keyboard devices without grabbing them, so nothing is taken from other programs; the style keys (Alt+digit, Alt+arrows) are claimed only while a dictation records. | The idle style keys (Ctrl+Alt+digit) are claimed one by one and a digit the desktop or an app holds is skipped. |
| Linux, GNOME on Wayland | The app's GNOME Shell extension provides the keys, or, without it, the desktop's GlobalShortcuts portal (GNOME 48 and later): the app proposes its shortcuts (`Shift+Super+F23`, `Super+Alt+R`, `Super+Alt+Left/Right`) and GNOME asks you to approve them. | The desktop decides: GNOME shows the conflict when you approve, and you can change any of them later in Settings > Keyboard. The app opens no keyboard device on GNOME. |

**Device buttons** (`devices.toml`): a catalogued USB device's button runs a dictation action, on each system its own way, once its profile is on. Every profile is off by default; one line in your settings folder's `devices.toml` turns one on: `device = [{ id = "dji-mic-mini-2s", enabled = true }]` (or the same line under `[devices]` in `hosts/<computer>.toml`, for one computer). macOS and Linux pick it up at once, Windows when the app next starts. While a profile is off nothing is opened, watched or blocked for its device; on Linux the packages' remap still ships, so the button sends its spare key, which nothing acts on. macOS: the app opens the device exclusively while its profile is on and it is connected (Input Monitoring), so its original key never reaches the system; another program that holds the device exclusively wins, and the log says so. Windows: while the device is connected and its profile is on, the app blocks that key (the DJI receiver's Volume Up) from every keyboard, since Windows cannot tell which device sent it. Linux: the .deb and .rpm remap the button on that device only to a spare key the app listens for (X11) or the GNOME Shell extension binds; while the app is not running the button does nothing.

On every system a settings file that does not parse keeps the settings in force, and the problem is reported with its `file:line:column`. On the Mac a hotkeys save that removes the file or leaves no hotkeys also keeps the hotkeys in force (restart the app to turn them all off).

`dictation config init` copies these examples into the settings folder (never over a file; `--example NAME` copies one, by its name without `.toml`), `dictation config check` reports every problem, `dictation config effective` prints what each customization resolves to, and `dictation config adopt --from DIR (--dry-run | --apply)` makes a device read exactly its own files (built-in entries off; `--copy` copies them in instead of pointing at them, never moving or overwriting; `adopt --revert` undoes it). A deploy script can run `adopt` against a checkout that keeps a device's own files, so the device reads the same files it always has; hotkeys are not pointed at but copied into the settings folder when it has none, because they are read from the settings folder only.

## Where the pill lives: `[pill] placement`

One key in `config.toml`, the same on every computer, so a settings folder shared between computers gives the same choice everywhere:

```toml
[pill]
placement = "front"   # or "behind", or "tray"
```

- **`front`** (the default): the pill floats above every window.
- **`behind`**: the pill stays under the windows, so it never covers anyone's work; you see it where nothing covers it.
- **`tray`**: the app lives in the system's own place for background apps (the menu bar on a Mac, the notification area on Windows, the panel's tray on Linux). Its icon shows what the app is doing and opens the pill's menu; a small pill appears only while a dictation records and goes when it is done.

| | Mac | Windows 10 and 11 | Linux on X11 | GNOME on Wayland |
|---|---|---|---|---|
| `front` | yes | yes | yes | yes (the top-bar label) |
| `behind` | yes: under every window, above the desktop icons | yes: at the bottom of the z-order, above the desktop | yes: the window manager's "below" state | no: GNOME lets no app put its window behind others |
| `tray` | yes: a menu-bar item | yes: a notification-area icon | yes, where the panel shows tray icons; otherwise `front` | yes: the extension's top-bar microphone stays between dictations |

In the tray, a click on the icon opens the pill's own menu (on Linux and Windows a right click too; on a Mac the item takes either click). Windows puts a new icon among the hidden icons, and only you can bring it to the taskbar: the first time, a notification says where it is and how to keep it in view (Settings, Personalization, Taskbar, Other system tray icons). On a Mac, hold ⌘ and drag the item to move it among the others. On Linux the icon needs a tray in the panel; if the tray goes away (the panel restarts), the idle pill shows until it is back.

Behind, the pill still takes clicks where you can see it (on the desktop, or with every window moved aside), and dragging it works as in front. The Mac reads a change at once; Windows and Linux at their next start. A computer that cannot do the placement you chose uses `front`, and its log says why in one line (`[pill] placement behind asked for, front in effect: …`); `dictation config check` reports a value that is not one of the three. Where you dragged the pill is not a setting: each computer keeps it in its own state folder (its top-left corner, put back on the same monitor; a monitor that is gone puts the pill back at its default place).
