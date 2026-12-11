// shot.js -- a screenshot of a GNOME Shell session for the GNOME tests only (linux/test/gnome-e2e.sh): what
// the person sees at each guide step. The Shell's own Screenshot API cannot encode a PNG in the OrbStack test
// machine (gdk-pixbuf 2.44 encodes through glycin, whose sandboxed loader dies under Rosetta: "init mmap: Out
// of memory" inside its 16 GB RLIMIT_AS), so this records one frame of the monitor through mutter's
// org.gnome.Mutter.ScreenCast API and GStreamer (pipewiresrc ! pngenc, libpng). While it records, the Shell
// may show its screen-sharing indicator in the top bar; the person never sees that one.
// Run: gjs -m shot.js OUT.png
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const [out] = ARGV;
const bus = Gio.DBus.session;
const NAME = 'org.gnome.Mutter.ScreenCast';
const call = (path, iface, method, args, type) => bus.call_sync(NAME, path, iface, method, args, type ? new GLib.VariantType(type) : null, Gio.DBusCallFlags.NONE, -1, null);
const [session] = call('/org/gnome/Mutter/ScreenCast', NAME, 'CreateSession', new GLib.Variant('(a{sv})', [{}]), '(o)').deepUnpack();
const [stream] = call(session, `${NAME}.Session`, 'RecordMonitor', new GLib.Variant('(sa{sv})', ['', {'cursor-mode': new GLib.Variant('u', 0)}]), '(o)').deepUnpack();
const loop = new GLib.MainLoop(null, false);
let rc = 1;
bus.signal_subscribe(NAME, `${NAME}.Stream`, 'PipeWireStreamAdded', stream, null, Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _n, params) => {
    const [node] = params.deepUnpack();
    const argv = ['gst-launch-1.0', '-q', 'pipewiresrc', `path=${node}`, 'num-buffers=1', '!', 'videoconvert', '!', 'pngenc', 'snapshot=false', '!', 'multifilesink', `location=${out}.%d`];
    const p = Gio.Subprocess.new(argv, Gio.SubprocessFlags.NONE);
    // A headless monitor sends a frame when it is damaged; the stream's start sends the first one.
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 15, () => { p.force_exit(); return GLib.SOURCE_REMOVE; });
    p.wait_async(null, (proc, res) => {
        proc.wait_finish(res);
        for (let i = 0; i >= 0; i--) {
            const f = Gio.File.new_for_path(`${out}.${i}`);
            if (f.query_exists(null)) {
                f.move(Gio.File.new_for_path(out), Gio.FileCopyFlags.OVERWRITE, null, null);
                rc = 0;
                break;
            }
        }
        loop.quit();
    });
});
call(session, `${NAME}.Session`, 'Start', null);
GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 40, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
loop.run();
try { call(session, `${NAME}.Session`, 'Stop', null); } catch (_e) { /* the session may have closed itself */ }
System.exit(rc);
