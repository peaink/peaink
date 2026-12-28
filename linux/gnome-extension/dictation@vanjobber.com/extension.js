// The dictation app (its name: metadata.json, generated from brand.toml) for GNOME Shell (50): the thin part inside the compositor (PR #197's option C+).
// The Rust daemon (`dictation --pill --gnome`) records, transcribes and decides; this extension
// owns what only the Shell can do on Wayland:
//   - the hotkey (Main.wm.addKeybinding; the Copilot key by default), sent as Tap("polished")
//     or Tap("raw") to com.vanjobber.dictation, and a device profile's spare key (XF86Launch1-4) as
//     Tap("device:prog1") .. Tap("device:prog4"), bound only while the daemon's DeviceKeys names it (an enabled
//     profile uses it; every profile is off by default, so out of the box no device key is bound);
//   - the pill, as a top-bar indicator fed by the daemon's State(state, message) signal;
//   - the paste: on Deliver(job, text) it saves the clipboard's text, sets CLIPBOARD and PRIMARY
//     from the compositor (St.Clipboard: no wl-copy popup, no flicker; a copy another program makes
//     meanwhile is saved instead, so it is never lost), presses Ctrl+V, or
//     Ctrl+Shift+V when the focused window is a terminal (global.display.focus_window), with a
//     virtual keyboard, puts the old text back after 600 ms if nobody has copied since,
//     and answers Delivered(job, ok, error);
//   - the cancel control (item 473): a button after the pill's words while a dictation records, transcribes or is
//     polished, which calls Cancel. Its symbol and label are the daemon's (Status: cancel_symbol, cancel_label,
//     from dictation-core and the seat's words), never typed here. A click logs the focused window before and
//     after it, so a test (or a person reading the journal) sees the click left the focus with the app.
// Status: run first on 2026-11-30 in the GNOME test machine (GNOME Shell 50.1, the laptop's packages;
// linux/test/gnome-e2e.sh): ACTIVE with no error, the Copilot key through mutter's input path, the paste with
// Ctrl+V and Ctrl+Shift+V, the clipboard put back. Not yet run on a real laptop (her keyboard, IBus, GDM).

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import St from 'gi://St';
import Clutter from 'gi://Clutter';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const IFACE = `<node><interface name="com.vanjobber.dictation1">
  <method name="Tap"><arg type="s" direction="in" name="side"/></method>
  <method name="Cancel"/>
  <method name="Delivered"><arg type="t" direction="in" name="job"/><arg type="b" direction="in" name="ok"/><arg type="s" direction="in" name="error"/></method>
  <method name="Status"><arg type="s" direction="out" name="json"/></method>
  <method name="Placement"><arg type="s" direction="out" name="placement"/></method>
  <method name="DeviceKeys"><arg type="as" direction="out" name="keys"/></method>
  <signal name="Deliver"><arg type="t" name="job"/><arg type="s" name="text"/></signal>
  <signal name="State"><arg type="s" name="state"/><arg type="s" name="message"/></signal>
  <signal name="DeviceKeys"><arg type="as" name="keys"/></signal>
</interface></node>`;
const DictationProxy = Gio.DBusProxy.makeProxyWrapper(IFACE);
const SETTLE_MS = 150;
/// The spare keys a device profile may use (dictation-core src/devices.rs LinuxKey: prog1 to prog4).
const DEVICE_KEYS = [1, 2, 3, 4];
const RESTORE_MS = 600;
/// How often a clipboard that keeps changing is saved again before the text goes on all the same, the latest save the
/// one put back (the same number on every system).
const SAVE_TRIES = 5;

export default class DictationExtension extends Extension {
    enable() {
        this._settings = this.getSettings();
        this._proxy = new DictationProxy(Gio.DBus.session, 'com.vanjobber.dictation', '/com/vanjobber/dictation');
        this._signals = [
            this._proxy.connectSignal('Deliver', (_p, _sender, [job, text]) => this._deliver(job, text)),
            this._proxy.connectSignal('State', (_p, _sender, [state, message]) => {
                // A daemon that started before this extension asked: its first state also says it is there.
                if (this._tray === null)
                    this._askPlacement();
                this._show(state, message);
            }),
            this._proxy.connectSignal('DeviceKeys', (_p, _sender, [keys]) => this._bindDeviceKeys(keys)),
        ];
        this._indicator = new PanelMenu.Button(0.0, this.metadata.name, true);
        const box = new St.BoxLayout();
        // `[pill] placement = "tray"` (item 184): a microphone in the top bar between dictations,
        // the app's place there as a tray icon is elsewhere; hidden otherwise.
        this._icon = new St.Icon({icon_name: 'audio-input-microphone-symbolic', style_class: 'system-status-icon', visible: false});
        this._label = new St.Label({text: '', y_align: Clutter.ActorAlign.CENTER, style_class: 'dictation-pill'});
        // can_focus false: a click takes no keyboard focus from the app being dictated into.
        this._cancel = new St.Button({label: '', can_focus: false, visible: false, y_align: Clutter.ActorAlign.CENTER, style_class: 'dictation-cancel', style: 'padding: 0 6px;'});
        this._cancel.connect('clicked', () => this._cancelClicked());
        box.add_child(this._icon);
        box.add_child(this._label);
        box.add_child(this._cancel);
        this._indicator.add_child(box);
        Main.panel.addToStatusArea(this.uuid, this._indicator);
        // Where the control is on the screen, said when its place changes (the GNOME test clicks it there).
        // Its own allocation is relative to its parent, so every ancestor up to the stage is watched: the top
        // bar's right box moves as a whole when the Shell adds an indicator (a screen cast's, for one).
        this._placeIds = [];
        for (let a = this._cancel; a; a = a.get_parent())
            this._placeIds.push([a, a.connect('notify::allocation', () => this._sayPlace())]);
        this._tray = null; // unknown until the daemon answers Placement
        this._state = 'idle';
        this._show('idle', '');
        // The placement is the daemon's to say; asked now and whenever the daemon (re)starts.
        this._askPlacement();
        this._deviceBound = [];
        this._deviceSaid = false;
        this._ownerId = this._proxy.connect('notify::g-name-owner', () => {
            this._askPlacement();
            this._askDeviceKeys();
        });
        const mode = Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW | Shell.ActionMode.POPUP;
        this._mode = mode;
        Main.wm.addKeybinding('dictate', this._settings, Meta.KeyBindingFlags.IGNORE_AUTOREPEAT, mode, () => this._tap('polished'));
        Main.wm.addKeybinding('dictate-raw', this._settings, Meta.KeyBindingFlags.IGNORE_AUTOREPEAT, mode, () => this._tap('raw'));
        // Device profiles (item 474): a catalogued device's button, remapped by the packages' hwdb file to a spare key
        // on that device only. Bound only for the keys the daemon says an enabled profile uses (DeviceKeys, asked now
        // and whenever the daemon (re)starts, and signalled when the settings change); none by default.
        this._askDeviceKeys();
        const seat = Clutter.get_default_backend().get_default_seat();
        this._keyboard = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
        this._timeouts = new Set();
        this._watchClipboard();
    }

    disable() {
        Main.wm.removeKeybinding('dictate');
        Main.wm.removeKeybinding('dictate-raw');
        for (const key of this._deviceBound ?? [])
            Main.wm.removeKeybinding(`device-${key}`);
        this._deviceBound = null;
        for (const id of this._signals ?? [])
            this._proxy.disconnectSignal(id);
        if (this._ownerId)
            this._proxy.disconnect(this._ownerId);
        for (const id of this._timeouts ?? [])
            GLib.source_remove(id);
        if (this._selectionId)
            global.display.get_selection().disconnect(this._selectionId);
        this._selectionId = null;
        for (const [a, id] of this._placeIds ?? [])
            a.disconnect(id);
        this._placeIds = null;
        this._indicator?.destroy();
        this._indicator = this._label = this._icon = this._cancel = this._proxy = this._keyboard = this._settings = null;
        this._signals = this._timeouts = this._ownerId = null;
    }

    _tap(side) {
        this._proxy.TapRemote(side, (_r, err) => {
            if (err)
                this._show('failed', `${this.metadata.name} daemon: ${err.message}`);
        });
    }

    _focusName() {
        const w = global.display.focus_window;
        return w ? `${w.get_wm_class() ?? w.get_gtk_application_id() ?? '?'} "${w.get_title() ?? ''}"` : 'none';
    }


    _sayPlace() {
        if (!this._cancel?.visible)
            return;
        const [x, y] = this._cancel.get_transformed_position();
        const [w, h] = this._cancel.get_transformed_size();
        const at = `${Math.round(x + w / 2)},${Math.round(y + h / 2)}`;
        if (at !== this._cancelAt) {
            this._cancelAt = at;
            console.log(`${this.metadata.name}: the cancel control is at ${at}`);
        }
    }
    _cancelClicked() {
        const before = this._focusName();
        this._proxy.CancelRemote((_r, err) => {
            if (err)
                this._show('failed', `${this.metadata.name} daemon: ${err.message}`);
        });
        this._later(300, () => console.log(`${this.metadata.name}: cancel clicked; focus before ${before}, after ${this._focusName()}`));
    }

    // The cancel control's symbol and label, as the daemon says them (its Status).
    _askWords() {
        this._proxy.StatusRemote((r, err) => {
            if (err || !this._cancel)
                return;
            try {
                const st = JSON.parse(r[0]);
                if (st.cancel_symbol) {
                    this._cancel.label = st.cancel_symbol;
                    this._cancel.accessible_name = st.cancel_label ?? '';
                    this._show(this._state, this._message ?? '');
                }
            } catch (e) {
                console.warn(`${this.metadata.name}: the daemon's status did not parse: ${e}`);
            }
        });
    }

    /// The daemon's device keys (prog1..prog4 of its enabled device profiles); with no daemon, none.
    _askDeviceKeys() {
        if (!this._proxy?.g_name_owner) {
            this._bindDeviceKeys([]);
            return;
        }
        this._proxy.DeviceKeysRemote((r, err) => {
            if (err) {
                console.warn(`${this.metadata.name}: the daemon did not say its device keys: ${err.message}`);
                return;
            }
            this._bindDeviceKeys(r[0]);
        });
    }

    /// Binds exactly `keys` (each one of prog1..prog4) and unbinds every other device key.
    _bindDeviceKeys(keys) {
        if (!this._deviceBound)
            return;
        const want = DEVICE_KEYS.map(n => `prog${n}`).filter(k => keys.includes(k));
        for (const key of this._deviceBound.filter(k => !want.includes(k)))
            Main.wm.removeKeybinding(`device-${key}`);
        for (const key of want.filter(k => !this._deviceBound.includes(k)))
            Main.wm.addKeybinding(`device-${key}`, this._settings, Meta.KeyBindingFlags.IGNORE_AUTOREPEAT, this._mode, () => this._tap(`device:${key}`));
        const changed = want.join() !== this._deviceBound.join();
        this._deviceBound = want;
        if (changed || !this._deviceSaid) {
            this._deviceSaid = true;
            console.log(`${this.metadata.name}: device keys bound: ${want.length ? want.join(', ') : 'none'}`);
        }
    }

    _askPlacement() {
        if (!this._proxy?.g_name_owner)
            return;
        this._askWords();
        this._proxy.PlacementRemote((r, err) => {
            if (!this._indicator)
                return;
            if (err) {
                console.warn(`${this.metadata.name}: the daemon did not say its placement: ${err.message}`);
                return;
            }
            const tray = r[0] === 'tray';
            if (tray !== this._tray)
                console.log(`${this.metadata.name}: placement ${r[0]}`);
            this._tray = tray;
            this._show(this._state, this._message ?? '');
        });
    }

    _show(state, message) {
        const words = {
            idle: '', recording: `● ${message || 'Recording'}`, transcribing: 'Transcribing…', polishing: 'Polishing…',
            done: '✓', failed: `✕ ${message}`, refused: `✕ ${message}`,
        };
        this._state = state;
        this._message = message;
        this._label.text = words[state] ?? state;
        this._label.visible = state !== 'idle';
        this._icon.visible = state === 'idle' && this._tray === true;
        this._indicator.visible = state !== 'idle' || this._tray === true;
        this._cancel.visible = ['recording', 'transcribing', 'polishing'].includes(state) && this._cancel.label !== '';

        // Said once per enable, so a person (or the GNOME test) can see the tray took effect.
        if (this._icon.visible && !this._saidShown) {
            this._saidShown = true;
            console.log(`${this.metadata.name}: the microphone is in the top bar between dictations`);
        }
    }

    _later(ms, fn) {
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            this._timeouts.delete(id);
            fn();
            return GLib.SOURCE_REMOVE;
        });
        this._timeouts.add(id);
    }

    _press(keyvals) {
        const t = Clutter.get_current_event_time() * 1000;
        for (const k of keyvals)
            this._keyboard.notify_keyval(t, k, Clutter.KeyState.PRESSED);
        for (const k of [...keyvals].reverse())
            this._keyboard.notify_keyval(t, k, Clutter.KeyState.RELEASED);
    }

    /// Counts every change of CLIPBOARD, whoever makes it. The Shell makes them all on this thread, so a count compared
    /// and a text set in one callback have nothing in between.
    _watchClipboard() {
        this._copies = 0;
        this._selectionId = global.display.get_selection().connect('owner-changed', (_s, type) => {
            if (type === Meta.SelectionType.SELECTION_CLIPBOARD)
                this._copies++;
        });
    }

    /// The clipboard's text, to put back: read again while another program copies during the read.
    _saveClipboard(clipboard, done, tries = SAVE_TRIES) {
        const at = this._copies;
        clipboard.get_text(St.ClipboardType.CLIPBOARD, (_c, old) => {
            if (this._copies !== at && tries > 1)
                this._saveClipboard(clipboard, done, tries - 1);
            else
                done(old);
        });
    }

    _deliver(job, text) {
        const clipboard = St.Clipboard.get_default();
        const answer = (ok, error) => this._proxy.DeliveredRemote(job, ok, error ?? '', () => {});
        // The IM may hold a half-typed pinyin word: reset it so the paste does not commit it too.
        Main.inputMethod?.reset?.();
        this._saveClipboard(clipboard, old => {
            clipboard.set_text(St.ClipboardType.CLIPBOARD, text);
            const ours = this._copies;
            clipboard.set_text(St.ClipboardType.PRIMARY, text);
            const win = global.display.focus_window;
            const cls = win?.get_wm_class() ?? win?.get_gtk_application_id() ?? '';
            const terminal = this._settings.get_strv('terminal-classes').includes(cls);
            this._later(SETTLE_MS, () => {
                try {
                    this._press(terminal ? [Clutter.KEY_Control_L, Clutter.KEY_Shift_L, Clutter.KEY_v] : [Clutter.KEY_Control_L, Clutter.KEY_v]);
                } catch (e) {
                    answer(false, `${e}`);
                    return;
                }
                this._later(RESTORE_MS, () => {
                    if (this._copies === ours && old)
                        clipboard.set_text(St.ClipboardType.CLIPBOARD, old);
                    answer(true, '');
                });
            });
        });
    }
}
