//! The engine's screen on X11 (feature `local-asr`, off in every public build; stage 2, 2026-12-25): a window of its
//! own, drawn into one pixel buffer with [`crate::draw`] (the pill's and the key-term panel's way: no toolkit, no new
//! package on a seat), from [`crate::engine_screen`]'s nodes, which hold every label, role, state and the focus order
//! as data. What it says and what each button does is dictation-core's `local_asr::screen`, the same on every system.
//!
//! A PROCESS OF ITS OWN. The pill menu's "Speech on this computer…" starts `<seat> engine-window`, which exits when the
//! window closes, so the resident holds nothing for it. It is an ordinary managed window (title bar, the window
//! manager's close button and focus), since a download takes minutes and the person may switch away meanwhile. One at
//! a time: a second start finds the lock (`local-asr/window.lock`) held and leaves. Closing it while a download runs
//! stops the download; what was fetched is kept.
//!
//! SCREEN READERS (item 912). Drawn without a toolkit, the window speaks AT-SPI through [`crate::atspi`]: after every
//! change it hands the bridge [`es::accessible`]'s tree (every node with its role, name, description, state, the
//! progress bar's value, the focus), and it acts on what the screen reader asks (press, focus) as a key would. It
//! announces the notice when it changes (an error assertively) and the download every 10 %. Nothing connects while no
//! screen reader is on. The terminal still does every step in plain sentences: `dictation local-engine help`.
//! Keyboard use is complete (engine_screen's KEYS), and the light and dark appearances follow the desktop's
//! colour-scheme preference (the settings portal's `org.freedesktop.appearance color-scheme`), else light.
//!
//! THE RECORD (`--demo NAME`, the core's `screen::demo`): the named screen over a host that pretends, reading and
//! writing nothing; `--appearance light|dark`; `--shot FILE.png` writes the drawn window (title bar excepted: that is
//! the window manager's) and leaves without mapping it; `--dump` prints every node (role, name, description, state,
//! rectangle) and the focus order as JSON lines, then the AT-SPI tree as a client prints it (`{"a11y": line}`).

use crate::draw::{Canvas, Fonts};
use crate::engine_screen::{self as es, Act, Lay, Measure, Palette, Role, Screen};
use crate::x11::X;
use dictation_core::local_asr::screen::{self, Session};
use std::sync::Arc;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

struct FontMeasure<'a>(&'a mut Fonts);

impl Measure for FontMeasure<'_> {
    fn wrap(&mut self, t: &str, px: f32, max: f32) -> Vec<String> {
        self.0.wrap(t, px, max)
    }
    fn width(&mut self, t: &str, px: f32) -> f32 {
        self.0.width(t, px)
    }
    fn line(&self, px: f32) -> f32 {
        (self.0.height(px) * 1.25).ceil()
    }
}

/// The desktop's preference through the settings portal: 1 is "prefer dark". None when the portal does not say.
fn portal_dark() -> Option<bool> {
    let mut c = crate::dbus::Conn::session().ok()?;
    let m = c.call("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings", "ReadOne", &("org.freedesktop.appearance", "color-scheme")).ok()?;
    let v: zbus::OwnedVariant = m.body().deserialize().ok()?;
    // ReadOne answers the value itself; some portals answer it wrapped once more, as Read does.
    let n: u32 = match &*v {
        zbus::Variant::U32(n) => *n,
        zbus::Variant::Variant(inner) => match &**inner {
            zbus::Variant::U32(n) => *n,
            _ => return None,
        },
        _ => return None,
    };
    Some(n == 1)
}

/// Draws the laid-out screen.
pub fn render(sc: &Screen, fonts: &mut Fonts, p: &Palette) -> Canvas {
    let lay = &sc.lay;
    let mut cv = Canvas::new(lay.w as usize, lay.h as usize, p.bg);
    for (i, n) in lay.nodes.iter().enumerate() {
        let r = n.rect;
        let line = |fonts: &Fonts, px: f32| (fonts.height(px) * 1.25).ceil();
        match n.role {
            Role::Heading | Role::Label | Role::Group | Role::Status(_) => {
                let colour = match n.role {
                    Role::Status(t) => p.tone(t),
                    _ => p.text,
                };
                let px = n.px;
                let lh = line(fonts, px);
                for (k, l) in n.lines.iter().enumerate() {
                    fonts.draw(&mut cv, r.x, r.y + k as f32 * lh, l, px, colour);
                }
            }
            Role::RadioButton => {
                let (fg, sub) = if n.enabled { (p.text, p.secondary) } else { (p.disabled, p.disabled) };
                let cy = r.y + line(fonts, es::TEXT_PX) / 2.0;
                cv.circle(r.x + es::RADIO / 2.0, cy, es::RADIO / 2.0, if n.enabled { p.button_border } else { p.disabled });
                cv.circle(r.x + es::RADIO / 2.0, cy, es::RADIO / 2.0 - 1.5, p.bg);
                if n.checked {
                    cv.circle(r.x + es::RADIO / 2.0, cy, es::RADIO / 2.0 - 4.0, if n.enabled { p.accent } else { p.disabled });
                }
                let x = r.x + es::RADIO + 10.0;
                fonts.draw(&mut cv, x, r.y, &n.lines[0], es::TEXT_PX, fg);
                let mut y = r.y + line(fonts, es::TEXT_PX);
                for l in &n.lines[1..] {
                    fonts.draw(&mut cv, x, y, l, es::SMALL_PX, sub);
                    y += line(fonts, es::SMALL_PX);
                }
            }
            Role::ProgressBar => {
                cv.round_rect(r.x, r.y, r.w, r.h, r.h / 2.0, p.track);
                let w = (r.w * n.value.clamp(0.0, 1.0)).max(r.h);
                cv.round_rect(r.x, r.y, w, r.h, r.h / 2.0, p.accent);
            }
            Role::PushButton => {
                let border = if n.default && n.enabled { p.accent } else { p.button_border };
                cv.round_rect(r.x, r.y, r.w, r.h, 6.0, border);
                let t = if n.default && n.enabled { 2.0 } else { 1.0 };
                cv.round_rect(r.x + t, r.y + t, r.w - 2.0 * t, r.h - 2.0 * t, 5.0, p.button);
                let lw = fonts.width(&n.name, es::TEXT_PX);
                let lh = fonts.height(es::TEXT_PX);
                fonts.draw(&mut cv, r.x + (r.w - lw) / 2.0, r.y + (r.h - lh) / 2.0, &n.name, es::TEXT_PX, if n.enabled { p.text } else { p.disabled });
            }
        }
        if sc.focus == Some(i) {
            // The focus ring: 2 px, 3 px outside the control.
            let (x, y, w, h) = (r.x as i32 - 3, r.y as i32 - 3, r.w as i32 + 6, r.h as i32 + 6);
            cv.frame(x, y, w, h, p.focus);
            cv.frame(x + 1, y + 1, w - 2, h - 2, p.focus);
        }
    }
    cv
}

/// One JSON line per node, then the focus order (the gate's test; the same data an AT-SPI layer will read).
pub fn dump(sc: &Screen) {
    for (i, n) in sc.lay.nodes.iter().enumerate() {
        let role = match n.role {
            Role::Heading => "heading".to_string(),
            Role::Label => "label".into(),
            Role::Group => "group".into(),
            Role::RadioButton => "radio button".into(),
            Role::ProgressBar => "progress bar".into(),
            Role::Status(t) => format!("status ({t:?})").to_lowercase(),
            Role::PushButton => "push button".into(),
        };
        println!("{}", serde_json::json!({"index": i, "role": role, "name": n.name, "description": n.description, "enabled": n.enabled, "checked": n.checked, "default": n.default, "focused": sc.focus == Some(i), "focusable": n.focusable(), "value": n.value, "rect": [n.rect.x, n.rect.y, n.rect.w, n.rect.h]}));
    }
    println!("{}", serde_json::json!({"focus_order": sc.focus_order()}));
    for l in es::accessible(sc, (0, 0), false).lines() {
        println!("{}", serde_json::json!({"a11y": l}));
    }
}

struct Win {
    x: X,
    win: Window,
    gc: Gcontext,
    fonts: Fonts,
    s: Session,
    sc: Screen,
    p: Palette,
    size: (u16, u16),
    a11y: crate::atspi::Bridge,
    /// The window has the keyboard (X focus).
    active: bool,
    /// What was last announced: the notice, and the download's tenth.
    said: (Option<String>, Option<u64>),
}

/// The window's number in the bridge (one window per process).
const A11Y_WIN: u32 = 1;

impl Win {
    fn relayout(&mut self) {
        let keep = self.sc.focused().map(|n| n.target);
        let v = self.s.view();
        let lay: Lay = es::layout(&v, &mut FontMeasure(&mut self.fonts));
        self.sc = Screen::new(lay, self.s.busy(), keep);
        let size = (self.sc.lay.w as u16, self.sc.lay.h as u16);
        if size != self.size && self.win != 0 {
            self.size = size;
            let _ = self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().width(u32::from(size.0)).height(u32::from(size.1)));
            set_fixed_size(&self.x, self.win, size);
            let _ = self.x.conn.change_property8(PropMode::REPLACE, self.win, self.x.atoms._NET_WM_NAME, self.x.atoms.UTF8_STRING, self.sc.lay.title.as_bytes());
        }
        self.draw();
    }

    fn draw(&mut self) {
        if self.win == 0 {
            return;
        }
        let cv = render(&self.sc, &mut self.fonts, &self.p);
        crate::pill::put(&self.x, self.win, self.gc, &cv);
        let _ = self.x.flush();
        self.speak();
    }

    /// The tree to the screen-reader bridge, and the announcements: the notice when it changes (an error
    /// assertively), the download at every tenth. Cheap while no screen reader is on (a tree is built and kept).
    fn speak(&mut self) {
        let origin = self.x.conn.translate_coordinates(self.win, self.x.root, 0, 0).ok().and_then(|c| c.reply().ok()).map(|r| (i32::from(r.dst_x), i32::from(r.dst_y))).unwrap_or((0, 0));
        self.a11y.set(A11Y_WIN, es::accessible(&self.sc, origin, self.active), true);
        let v = self.s.view();
        let notice = v.notice.as_ref().map(|n| n.text.clone());
        if notice != self.said.0 {
            if let Some(n) = &v.notice {
                self.a11y.announce(A11Y_WIN, &n.text, n.tone == screen::Tone::Error);
            }
            self.said.0 = notice;
        }
        let tenth = v.progress.as_ref().map(|p| (p.fraction * 10.0).floor() as u64);
        if tenth != self.said.1 {
            if let (Some(p), Some(_)) = (&v.progress, self.said.1) {
                self.a11y.announce(A11Y_WIN, &p.words, false);
            }
            self.said.1 = tenth;
        }
    }

    /// What the screen reader asked for, done as the key or click would do it; false: close.
    fn requests(&mut self) -> bool {
        for r in self.a11y.pump() {
            match r {
                crate::atspi::Request::Act { key, .. } => {
                    let Some(i) = es::node_for(&self.sc, &key) else { continue };
                    let a = match self.sc.lay.nodes[i].target {
                        es::Target::Size(k) => Act::Select(k),
                        es::Target::Act(a) => Act::Press(a),
                        es::Target::None => Act::Nothing,
                    };
                    if !self.act(a) {
                        return false;
                    }
                }
                crate::atspi::Request::Focus { key, .. } => {
                    if let Some(i) = es::node_for(&self.sc, &key).filter(|&i| self.sc.lay.nodes[i].focusable()) {
                        self.sc.focus = Some(i);
                        self.draw();
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// Acts on a key or a click; false: close.
    fn act(&mut self, a: Act) -> bool {
        match a {
            Act::Nothing => {}
            Act::Redraw => self.draw(),
            Act::Select(i) => {
                self.s.select(i);
                self.relayout();
            }
            Act::Press(a) => {
                if self.s.press(a) == screen::Outcome::Close {
                    return false;
                }
                self.relayout();
            }
        }
        true
    }
}

/// WM_NORMAL_HINTS with the minimum and maximum size equal: the window is as large as its content.
fn set_fixed_size(x: &X, win: Window, (w, h): (u16, u16)) {
    let mut hints = [0u32; 18];
    hints[0] = (1 << 4) | (1 << 5); // PMinSize | PMaxSize
    hints[5] = u32::from(w);
    hints[6] = u32::from(h);
    hints[7] = u32::from(w);
    hints[8] = u32::from(h);
    let _ = x.conn.change_property32(PropMode::REPLACE, win, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints);
}

/// `<seat> engine-window [--demo NAME] [--appearance light|dark] [--shot FILE.png] [--dump]`; `host` is the seat's,
/// used unless a demo is named. Exit 0; 64 an unknown demo; 69 no X display; 74 the shot could not be written.
pub fn run(host: Option<(Arc<dyn screen::Host>, std::path::PathBuf)>, name: &str, args: &[String], log: fn(&str)) -> i32 {
    let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let demo = flag("--demo");
    let session = match &demo {
        Some(d) => match screen::demo::session(d, name) {
            Some(s) => s,
            None => {
                eprintln!("engine-window: no demo {d:?}; choose one of: {}", screen::demo::NAMES.join(", "));
                return 64;
            }
        },
        None => {
            let Some((h, models)) = host else { return 69 };
            let _ = std::fs::create_dir_all(&models);
            match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(models.join("window.lock")) {
                Ok(f) if f.try_lock().is_ok() => std::mem::forget(f),
                Ok(_) => {
                    eprintln!("engine-window: the window is already open");
                    return 0;
                }
                Err(e) => {
                    eprintln!("engine-window: {e}");
                    return 74;
                }
            }
            Session::new(h, name)
        }
    };
    let dark = match flag("--appearance").as_deref() {
        Some("dark") => true,
        Some("light") => false,
        _ => portal_dark().unwrap_or(false),
    };
    let p = if dark { es::DARK } else { es::LIGHT };
    let mut fonts = Fonts::load();
    let busy = session.busy();
    let lay = es::layout(&session.view(), &mut FontMeasure(&mut fonts));
    let sc = Screen::new(lay, busy, None);
    if args.iter().any(|a| a == "--dump") {
        dump(&sc);
    }
    if let Some(path) = flag("--shot") {
        let cv = render(&sc, &mut fonts, &p);
        return if std::fs::write(&path, cv.png()).is_ok() { 0 } else { 74 };
    }
    if args.iter().any(|a| a == "--dump") {
        return 0;
    }
    let x = match X::connect() {
        Ok(x) => x,
        Err(e) => {
            log(&format!("[local-asr] engine window: {e}"));
            eprintln!("engine-window: no X display ({e}); the same steps work in a terminal: dictation local-engine help");
            return 69;
        }
    };
    let a11y = crate::atspi::Bridge::new(dictation_core::brand::DISPLAY_NAME, log);
    let mut w = Win { x, win: 0, gc: 0, fonts, s: session, sc, p, size: (0, 0), a11y, active: false, said: (None, None) };
    let (ww, wh) = (w.sc.lay.w as u16, w.sc.lay.h as u16);
    let (Ok(win), Ok(gc)) = (w.x.conn.generate_id(), w.x.conn.generate_id()) else { return 69 };
    let aux = CreateWindowAux::new().background_pixel(p.bg).event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::KEY_PRESS | EventMask::FOCUS_CHANGE);
    if w.x.conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, win, w.x.root, 0, 0, ww, wh, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux).is_err() {
        return 69;
    }
    let brand = dictation_core::brand::identity::NAME;
    let title = w.sc.lay.title.clone();
    let _ = w.x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, format!("engine-window\0{brand}\0").as_bytes());
    let _ = w.x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes());
    let _ = w.x.conn.change_property8(PropMode::REPLACE, win, w.x.atoms._NET_WM_NAME, w.x.atoms.UTF8_STRING, title.as_bytes());
    let _ = w.x.conn.change_property32(PropMode::REPLACE, win, w.x.atoms.WM_PROTOCOLS, AtomEnum::ATOM, &[w.x.atoms.WM_DELETE_WINDOW]);
    set_fixed_size(&w.x, win, (ww, wh));
    let _ = w.x.conn.create_gc(gc, win, &CreateGCAux::new());
    w.win = win;
    w.gc = gc;
    w.size = (ww, wh);
    // Startup notification: a launcher's ID (the pill menu's pick, or a desktop launcher's) gives the window the
    // time of the click that opened it, so the window manager focuses it the way it would any window the person just
    // asked for. Started from a terminal there is none, and mutter leaves the focus where it is ("… is ready").
    let startup = startup_id();
    if let Some(id) = &startup {
        let _ = w.x.conn.change_property8(PropMode::REPLACE, win, w.x.atoms._NET_STARTUP_ID, w.x.atoms.UTF8_STRING, id.as_bytes());
        if let Some(t) = startup_time(id) {
            let _ = w.x.conn.change_property32(PropMode::REPLACE, win, w.x.atoms._NET_WM_USER_TIME, AtomEnum::CARDINAL, &[t]);
        }
    }
    let _ = w.x.conn.map_window(win);
    if let Some(id) = &startup {
        startup_done(&w.x, win, id);
    }
    let _ = w.x.flush();
    log("[local-asr] engine window open");
    let fd = w.x.fd();
    'outer: loop {
        loop {
            match w.x.next_event() {
                Ok(Some(ev)) => {
                    let go = match ev {
                        Event::Expose(e) if e.window == w.win && e.count == 0 => {
                            w.draw();
                            true
                        }
                        Event::KeyPress(k) => {
                            let state = u16::from(k.state);
                            let keysym = w.x.keysym(k.detail, state);
                            let a = w.sc.key(keysym, state & 1 != 0);
                            w.act(a)
                        }
                        Event::ButtonPress(b) if b.detail == 1 => {
                            let a = w.sc.click(f32::from(b.event_x), f32::from(b.event_y));
                            w.act(a)
                        }
                        Event::ClientMessage(c) if c.format == 32 && c.data.as_data32()[0] == w.x.atoms.WM_DELETE_WINDOW => false,
                        Event::FocusIn(f) if f.event == w.win => {
                            w.active = true;
                            w.speak();
                            true
                        }
                        Event::FocusOut(f) if f.event == w.win => {
                            w.active = false;
                            w.speak();
                            true
                        }
                        _ => true,
                    };
                    if !go {
                        break 'outer;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    log(&format!("[local-asr] engine window: X connection lost: {e}"));
                    break 'outer;
                }
            }
        }
        let _ = w.x.flush();
        // While a download runs the window wakes 5 times a second to move the bar; otherwise only for X.
        let timeout = if w.s.busy() { 200 } else { -1 };
        // X's socket and the screen-reader bridge's (none while no screen reader is on).
        let mut fds: Vec<libc::pollfd> = std::iter::once(fd).chain(w.a11y.fds()).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let timeout = if w.a11y.pending() { 0 } else { timeout };
        // SAFETY: pollfds for sockets this process owns, alive across the call.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        if !w.requests() {
            break 'outer;
        }
        // The download's progress or its end (relaid out: the focus stays where it was).
        if w.s.tick() {
            w.relayout();
        }
    }
    w.a11y.remove(A11Y_WIN);
    w.s.close();
    log("[local-asr] engine window closed");
    0
}

/// The startup notification ID a launcher passed (`DESKTOP_STARTUP_ID`, or `XDG_ACTIVATION_TOKEN`, which mutter also
/// takes from an X11 window's `_NET_STARTUP_ID`).
fn startup_id() -> Option<String> {
    ["DESKTOP_STARTUP_ID", "XDG_ACTIVATION_TOKEN"].iter().find_map(|v| dictation_core::env::var_os(v).map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty()))
}

/// The X server time an ID carries after `_TIME` (the startup-notification spec's convention), if any.
fn startup_time(id: &str) -> Option<u32> {
    id.rsplit_once("_TIME").and_then(|(_, t)| t.parse().ok()).filter(|&t| t != 0)
}

/// Tells the window manager the launch is complete: the spec's `remove:` message to the root window, in 20-byte
/// client messages (the first `_NET_STARTUP_INFO_BEGIN`, the rest `_NET_STARTUP_INFO`).
fn startup_done(x: &crate::x11::X, win: u32, id: &str) {
    let quoted = id.replace('\\', "\\\\").replace('"', "\\\"");
    let mut bytes = format!("remove: ID=\"{quoted}\"").into_bytes();
    bytes.push(0);
    for (i, chunk) in bytes.chunks(20).enumerate() {
        let mut data = [0u8; 20];
        data[..chunk.len()].copy_from_slice(chunk);
        let kind = if i == 0 { x.atoms._NET_STARTUP_INFO_BEGIN } else { x.atoms._NET_STARTUP_INFO };
        let ev = ClientMessageEvent::new(8, win, kind, data);
        let _ = x.conn.send_event(false, x.root, EventMask::PROPERTY_CHANGE, ev);
    }
}
