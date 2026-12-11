// keys.js -- press keys in a GNOME Shell session through mutter's own input path, for the GNOME tests only
// (linux/test/gnome-e2e.sh; never on a person's session). It opens one org.gnome.Mutter.RemoteDesktop
// session (the API gnome-remote-desktop uses) and sends evdev key codes with NotifyKeyboardKeycode, so each
// press goes through mutter's keymap and keybinding code exactly as a laptop key does: the Copilot key is the
// kernel's Left Meta + Left Shift + F23 (125, 42, 193; PR #197 § 13), and xkeyboard-config's FK23 decides
// whether GNOME sees XF86Assistant. The session lives as long as this process (mutter closes it when its
// D-Bus peer leaves), so it reads commands from stdin and answers each with one line:
//   chord 125 42 193     press in order, release in reverse
//   tap 56               press and release one key
//   home                 the pointer to the screen's top-left corner (a long relative move; item 473)
//   move 640 12          the pointer by that many logical pixels from where it is (relative, unaccelerated)
//   click                the left button pressed and released where the pointer is
// The pointer: in the headless Shell a virtual pointer's first event lands where it opens the overview (the hot
// corner), so a test that moves it turns hot corners off first (gnome-e2e.sh § 5b).
//   quit
// Run: gjs -m keys.js   (on the session bus of the Shell under test)
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GioUnix from 'gi://GioUnix';

const bus = Gio.DBus.session;
const call = (path, iface, method, args, type) => bus.call_sync('org.gnome.Mutter.RemoteDesktop', path, iface, method, args, type ?? null, Gio.DBusCallFlags.NONE, -1, null);
const [session] = call('/org/gnome/Mutter/RemoteDesktop', 'org.gnome.Mutter.RemoteDesktop', 'CreateSession', null, new GLib.VariantType('(o)')).deepUnpack();
const S = 'org.gnome.Mutter.RemoteDesktop.Session';
call(session, S, 'Start', null);
const key = (code, down) => call(session, S, 'NotifyKeyboardKeycode', new GLib.Variant('(ub)', [code, down]));
const move = (dx, dy) => call(session, S, 'NotifyPointerMotionRelative', new GLib.Variant('(dd)', [dx, dy]));
const button = (down) => call(session, S, 'NotifyPointerButton', new GLib.Variant('(ib)', [272, down])); // BTN_LEFT
const sleep = ms => GLib.usleep(ms * 1000);

const input = new Gio.DataInputStream({base_stream: new GioUnix.InputStream({fd: 0, close_fd: false})});
print(`ready ${session}`);
for (;;) {
    const [line] = input.read_line_utf8(null);
    if (line === null || line === 'quit')
        break;
    const [cmd, ...rest] = line.trim().split(/\s+/);
    const codes = rest.map(Number);
    try {
        if (cmd === 'chord') {
            for (const c of codes) { key(c, true); sleep(30); }
            for (const c of [...codes].reverse()) { key(c, false); sleep(30); }
        } else if (cmd === 'tap') {
            key(codes[0], true); sleep(30); key(codes[0], false);
        } else if (cmd === 'home') {
            move(-20000, -20000); sleep(50);
        } else if (cmd === 'move') {
            move(codes[0], codes[1]); sleep(50);
        } else if (cmd === 'click') {
            button(true); sleep(60); button(false);
        } else {
            print(`error unknown command ${cmd}`);
            continue;
        }
        print('ok');
    } catch (e) {
        print(`error ${e.message}`);
    }
}
call(session, S, 'Stop', null);
