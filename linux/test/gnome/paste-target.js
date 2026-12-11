// paste-target.js -- a GTK 4 window that records what a paste chord delivers, for the GNOME tests only
// (linux/test/gnome-e2e.sh). The Wayland twin of testkit's X11 paste-target: it takes keyboard focus, and on
// Ctrl+V or Ctrl+Shift+V reads the clipboard and appends "<chord>\t<text>" to OUT, so the test sees both the
// chord the extension chose for this window (terminal or not) and the text. Its application id is the
// window's app id, which is what the extension compares with terminal-classes. With CLIP, F5 puts that text on
// the clipboard (the person's copy; Wayland takes a selection only with the serial of a real input event, so
// it is done on a key press, not at start) and appends "copied\t<text read back>"; 2 s after each paste it
// appends "clipboard\t<text>", so the test sees whether the extension put the person's clipboard back.
// Run: gjs -m paste-target.js APP_ID OUT [CLIP]
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const [appId, out, clip] = ARGV;
const app = new Gtk.Application({application_id: appId, flags: Gio.ApplicationFlags.NON_UNIQUE});
const append = line => {
    const f = Gio.File.new_for_path(out);
    const s = f.append_to(Gio.FileCreateFlags.NONE, null);
    s.write_all(new TextEncoder().encode(`${line}\n`), null);
    s.close(null);
};
app.connect('activate', () => {
    const win = new Gtk.ApplicationWindow({application: app, title: `paste target (${appId})`, default_width: 640, default_height: 360});
    const label = new Gtk.Label({label: `Paste target: ${appId}\nPress the Copilot key, speak, press it again.`, wrap: true});
    win.set_child(label);
    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, keyval, _code, state) => {
        // Every key the window receives, by name: a hotkey the Shell did not take arrives here instead.
        append(`key\t${Gdk.keyval_name(keyval)}\t${state}`);
        if (keyval === Gdk.KEY_F5 && clip) {
            win.get_clipboard().set(clip);
            win.get_clipboard().read_text_async(null, (c3, r3) => {
                let now = '';
                try { now = c3.read_text_finish(r3) ?? ''; } catch (e) { now = `(no text: ${e.message})`; }
                append(`copied\t${now}`);
            });
            return true;
        }
        const ctrl = (state & Gdk.ModifierType.CONTROL_MASK) !== 0;
        const shift = (state & Gdk.ModifierType.SHIFT_MASK) !== 0;
        if (!ctrl || Gdk.keyval_to_lower(keyval) !== Gdk.KEY_v)
            return false;
        const chord = shift ? 'ctrl+shift+v' : 'ctrl+v';
        win.get_clipboard().read_text_async(null, (cb, res) => {
            let text = '';
            try { text = cb.read_text_finish(res) ?? ''; } catch (e) { text = `(no text: ${e.message})`; }
            append(`${chord}\t${text}`);
            label.set_label(`Pasted with ${chord}:\n${text}`);
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2000, () => {
                win.get_clipboard().read_text_async(null, (c2, r2) => {
                    let now = '';
                    try { now = c2.read_text_finish(r2) ?? ''; } catch (e) { now = `(no text: ${e.message})`; }
                    append(`clipboard\t${now}`);
                });
                return GLib.SOURCE_REMOVE;
            });
        });
        return true;
    });
    win.add_controller(keys);
    // Whether the window has the keyboard: the test waits for "active\ttrue" before pressing anything.
    win.connect('notify::is-active', () => append(`active\t${win.is_active}`));
    win.present();
    GLib.idle_add(GLib.PRIORITY_DEFAULT, () => { append(`ready\t${appId}`); return GLib.SOURCE_REMOVE; });
});
app.run([]);
