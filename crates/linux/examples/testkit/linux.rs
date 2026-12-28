use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn arg(args: &[String], f: &str) -> Option<String> {
    args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("serve") => serve(arg(&args, "--port").unwrap().parse().unwrap(), PathBuf::from(arg(&args, "--log").unwrap())),
        Some("paste-target") => paste_target(&arg(&args, "--class").unwrap_or("testkit".into()), &PathBuf::from(arg(&args, "--out").unwrap())),
        Some("keyboard") => keyboard(&args),
        Some("clear-selection") => clear_selection(&arg(&args, "--name").unwrap_or("CLIPBOARD".into())),
        Some("copy-while-read") => copy_while_read(&arg(&args, "--old").unwrap(), &arg(&args, "--new").unwrap(), arg(&args, "--selection").as_deref().unwrap_or("CLIPBOARD")),
        Some("shot") => shot(&PathBuf::from(arg(&args, "--out").unwrap()), arg(&args, "--crop"), arg(&args, "--scale").map(|s| s.parse().unwrap()).unwrap_or(1)),
        Some("sni-watcher") => sni_watcher(&PathBuf::from(arg(&args, "--out").unwrap()), arg(&args, "--icon").map(PathBuf::from)),
        Some("panel") => panel(arg(&args, "--height").map(|h| h.parse().unwrap()).unwrap_or(27)),
        Some("tone") => tone(&PathBuf::from(arg(&args, "--out").unwrap()), arg(&args, "--seconds").unwrap().parse().unwrap(), arg(&args, "--db").map(|d| d.parse().unwrap()).unwrap_or(-20.0)),
        _ => {
            eprintln!("usage: testkit serve|paste-target|copy-while-read|keyboard|tone|shot|sni-watcher|panel");
            std::process::exit(64);
        }
    }
}

// ── sni-watcher ─────────────────────────────────────────────────────────────────────────────

/// A stand-in for a panel's tray (item 184): owns `org.kde.StatusNotifierWatcher` on the session bus, appends every
/// item that registers to `out` (one bus name a line), and, as a host would, reads the item's `IconPixmap` and writes
/// its 32-pixel icon to `icon` as a PNG (8x, on a panel grey) each time it registers or says `NewIcon`. zbus 5's own
/// connection (a dev-dependency): another D-Bus implementation than the item's. Runs until killed.
fn sni_watcher(out: &Path, icon: Option<PathBuf>) {
    use zbus5 as zbus;
    struct W {
        out: PathBuf,
        icon: Option<PathBuf>,
    }
    fn save_icon(conn: &zbus::blocking::Connection, item: &str, to: &Path) {
        let Ok(r) = conn.call_method(Some(item), "/StatusNotifierItem", Some("org.freedesktop.DBus.Properties"), "Get", &("org.kde.StatusNotifierItem", "IconPixmap")) else { return };
        let Ok(v) = r.body().deserialize::<zbus::zvariant::OwnedValue>() else { return };
        let Ok(pix) = <Vec<(i32, i32, Vec<u8>)>>::try_from(v) else { return };
        let Some((w, h, argb)) = pix.into_iter().find(|p| p.0 == 32) else { return };
        let (w, h, k) = (w as usize, h as usize, 8usize);
        let mut raw = Vec::with_capacity((w * k * 3 + 1) * h * k);
        for y in 0..h * k {
            raw.push(0);
            for x in 0..w * k {
                let i = ((y / k) * w + x / k) * 4;
                let a = argb[i] as u32;
                for c in 1..4 {
                    raw.push(((argb[i + c] as u32 * a + 0x3c * (255 - a)) / 255) as u8);
                }
            }
        }
        let _ = std::fs::write(to, dictation_linux::draw::png((w * k) as u32, (h * k) as u32, &raw));
    }
    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl W {
        fn register_status_notifier_item(&self, service: String) {
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.out).unwrap();
            writeln!(f, "{service}").unwrap();
            if let Some(to) = self.icon.clone() {
                std::thread::spawn(move || {
                    if let Ok(c) = zbus::blocking::Connection::session() {
                        save_icon(&c, &service, &to);
                    }
                });
            }
        }
        #[zbus(property)]
        fn is_status_notifier_host_registered(&self) -> bool {
            true
        }
    }
    let conn = zbus::blocking::connection::Builder::session().unwrap().name("org.kde.StatusNotifierWatcher").unwrap().serve_at("/StatusNotifierWatcher", W { out: out.to_path_buf(), icon: icon.clone() }).unwrap().build().unwrap();
    // NewIcon from any item: the icon again.
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface("org.kde.StatusNotifierItem").unwrap().member("NewIcon").unwrap().build();
    let signals = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(16)).unwrap();
    for m in signals.flatten() {
        if let (Some(to), Some(sender)) = (icon.as_ref(), m.header().sender().map(|s| s.to_string())) {
            save_icon(&conn, &sender, to);
        }
    }
}

// ── tone ────────────────────────────────────────────────────────────────────────────────────

fn tone(out: &Path, seconds: f32, db: f32) {
    let n = (16000.0 * seconds) as usize;
    let amp = 32767.0 * 10f32.powf(db / 20.0);
    let mut pcm = Vec::with_capacity(n * 2);
    for i in 0..n {
        let s = (amp * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 16000.0).sin()) as i16;
        pcm.extend(s.to_le_bytes());
    }
    let mut f = std::fs::File::create(out).unwrap();
    f.write_all(&dictation_core::audio::wav_header(pcm.len() as u32)).unwrap();
    f.write_all(&pcm).unwrap();
}

// ── serve ───────────────────────────────────────────────────────────────────────────────────

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'?'));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form(s: &str) -> HashMap<String, String> {
    s.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect()
}

fn read_req(s: &TcpStream) -> Option<Req> {
    let mut r = BufReader::new(s.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let method = it.next()?.to_string();
    let target = it.next()?.to_string();
    let (path, q) = target.split_once('?').unwrap_or((&target, ""));
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).ok()?;
    Some(Req { method, path: path.to_string(), query: form(q), headers, body })
}

fn respond(mut s: &TcpStream, status: u16, extra: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n", body.len());
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn b64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn jwt(claims: serde_json::Value) -> String {
    format!("{}.{}.sig", b64(br#"{"alg":"none"}"#), b64(claims.to_string().as_bytes()))
}

/// Whether the client closes the connection within `d` (a read sees the end of the stream).
fn closed_within(s: &TcpStream, d: std::time::Duration) -> bool {
    let end = std::time::Instant::now() + d;
    let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(50)));
    let mut b = [0u8; 1];
    let mut r = s;
    while std::time::Instant::now() < end {
        match r.read(&mut b) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return true,
        }
    }
    let _ = s.set_read_timeout(None);
    false
}

fn read_opt(dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(name)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn serve(port: u16, log: PathBuf) {
    let dir = log.parent().unwrap().to_path_buf();
    let challenges: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
    eprintln!("testkit serving on 127.0.0.1:{port}");
    for s in l.incoming().flatten() {
        let (dir, log, challenges) = (dir.clone(), log.clone(), challenges.clone());
        std::thread::spawn(move || {
            let Some(req) = read_req(&s) else { return };
            // `delay-transcribe` / `delay-polish` (milliseconds, files beside the log): hold the answer that long; a client
            // that closes the connection meanwhile is logged as {"client_aborted": path} and gets none (item 473).
            let delay = match req.path.as_str() {
                "/audio/transcriptions" | "/backend-api/transcribe" => read_opt(&dir, "delay-transcribe"),
                "/polish" => read_opt(&dir, "delay-polish"),
                _ => None,
            };
            if let Some(ms) = delay.and_then(|v| v.parse::<u64>().ok()) {
                if closed_within(&s, std::time::Duration::from_millis(ms)) {
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
                        let _ = writeln!(f, "{}", serde_json::json!({"client_aborted": req.path}));
                    }
                    return;
                }
            }
            let auth = req.headers.get("authorization").cloned().unwrap_or_default();
            let key_ok = auth == format!("Bearer {}", read_opt(&dir, "key").unwrap_or("test-key".into()));
            let body_text = String::from_utf8_lossy(&req.body).into_owned();
            let (status, out, extra): (u16, Vec<u8>, Vec<(&str, String)>) = match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/info") if key_ok => {
                    let api: i64 = read_opt(&dir, "api").and_then(|a| a.parse().ok()).unwrap_or(2);
                    (200, serde_json::json!({"service": "inkwire-stt", "api": api, "default_template": "structured", "templates": [{"id": "structured", "name": "Structured"}, {"id": "clean", "name": "Clean"}, {"id": "bullets", "name": "Bullets"}]}).to_string().into_bytes(), vec![])
                }
                ("POST", "/audio/transcriptions") if key_ok => match read_opt(&dir, "fail-transcribe").and_then(|s| s.parse().ok()) {
                    Some(code) => (code, br#"{"error":{"message":"told to fail"}}"#.to_vec(), vec![]),
                    None if !body_text.contains("name=\"model\"\r\n\r\nraw") || !body_text.contains("name=\"file\"") => (400, br#"{"error":{"message":"bad form"}}"#.to_vec(), vec![]),
                    None => (200, serde_json::json!({"text": read_opt(&dir, "text").unwrap_or("嗯，明天上午帮我看一下项目的进度。".into())}).to_string().into_bytes(), vec![]),
                },
                ("POST", "/polish") if key_ok => match read_opt(&dir, "fail-polish").and_then(|s| s.parse().ok()) {
                    Some(code) => (code, br#"{"error":{"message":"told to fail"}}"#.to_vec(), vec![]),
                    None => {
                        let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
                        (200, serde_json::json!({"text": format!("[{}] {}", v["template"].as_str().unwrap_or("?"), v["text"].as_str().unwrap_or(""))}).to_string().into_bytes(), vec![])
                    }
                },
                ("GET" | "POST", "/info" | "/audio/transcriptions" | "/polish") => (401, br#"{"error":{"message":"bad key"}}"#.to_vec(), vec![]),
                // ChatGPT: the sign-in page approves at once and redirects to the loopback.
                ("GET", "/oauth/authorize") => {
                    let q = &req.query;
                    let ok = q.get("code_challenge_method").map(String::as_str) == Some("S256") && q.get("response_type").map(String::as_str) == Some("code");
                    let code = format!("code-{}", q.get("state").map(|s| s.len()).unwrap_or(0));
                    challenges.lock().unwrap().insert(code.clone(), q.get("code_challenge").cloned().unwrap_or_default());
                    let loc = format!("{}?code={code}&state={}", q.get("redirect_uri").cloned().unwrap_or_default(), q.get("state").cloned().unwrap_or_default());
                    if ok { (302, Vec::new(), vec![("Location", loc)]) } else { (400, b"{}".to_vec(), vec![]) }
                }
                ("POST", "/oauth/token") => {
                    let f = form(&body_text);
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
                    let tokens = |refresh: &str| serde_json::json!({
                        "id_token": jwt(serde_json::json!({"email": "sam@example.com", "https://api.openai.com/auth": {"chatgpt_plan_type": "plus", "chatgpt_account_id": "acct-1"}})),
                        "access_token": jwt(serde_json::json!({"exp": now + 10 * 86400})), // PII-GATE-OK: a fake token minted at run time from made-up claims
                        "refresh_token": refresh,
                    }).to_string().into_bytes();
                    match f.get("grant_type").map(String::as_str) {
                        Some("authorization_code") => {
                            use sha2::Digest;
                            let want = challenges.lock().unwrap().remove(f.get("code").map(String::as_str).unwrap_or(""));
                            let got = b64(&sha2::Sha256::digest(f.get("code_verifier").cloned().unwrap_or_default().as_bytes()));
                            if want.as_deref() == Some(got.as_str()) { (200, tokens("refresh-1"), vec![]) } else { (400, br#"{"error":"invalid_grant"}"#.to_vec(), vec![]) }
                        }
                        _ => (200, tokens("refresh-2"), vec![]),
                    }
                }
                // A transcription proxy (proxy mode): the same upload, only with the proxy's own key.
                ("POST", "/proxy/transcribe") => {
                    if auth == "Bearer proxy-key-0123456789abcdef" && body_text.contains("name=\"file\"") && !req.headers.contains_key("chatgpt-account-id") {
                        (200, br#"{"text":"hello from the proxy"}"#.to_vec(), vec![])
                    } else {
                        (401, br#"{"detail":"bad key"}"#.to_vec(), vec![])
                    }
                }
                ("POST", "/backend-api/transcribe") => {
                    if auth.starts_with("Bearer ") && body_text.contains("name=\"file\"") {
                        (200, serde_json::json!({"text": read_opt(&dir, "text").unwrap_or("hello from the fake ChatGPT".into())}).to_string().into_bytes(), vec![])
                    } else {
                        (401, b"{}".to_vec(), vec![])
                    }
                }
                _ => (404, b"{}".to_vec(), vec![]),
            };
            respond(&s, status, &extra, &out);
            let line = serde_json::json!({"method": req.method, "path": req.path, "status": status, "bytes_in": req.body.len(), "auth_tail": auth.chars().rev().take(4).collect::<String>(), "content_length": req.headers.get("content-length"), "chunked": req.headers.get("transfer-encoding")});
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
                let _ = writeln!(f, "{line}");
            }
        });
    }
}

// ── shot ────────────────────────────────────────────────────────────────────────────────────

/// The X screen (the scratch session's Xvfb) as a PNG: `--crop X,Y,W,H` a part of it, `--scale N`
/// each pixel N times (nearest, for reading small text). PNG by `draw::png` (no image crate).
fn shot(out: &Path, crop: Option<String>, scale: usize) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::*;
    let (c, screen) = x11rb::connect(None).unwrap();
    let s = &c.setup().roots[screen];
    let (mut x, mut y, mut w, mut h) = (0i32, 0i32, s.width_in_pixels as i32, s.height_in_pixels as i32);
    if let Some(cr) = crop {
        let v: Vec<i32> = cr.split(',').map(|n| n.trim().parse().unwrap()).collect();
        (x, y) = (v[0].max(0), v[1].max(0));
        w = v[2].min(s.width_in_pixels as i32 - x);
        h = v[3].min(s.height_in_pixels as i32 - y);
    }
    let img = c.get_image(ImageFormat::Z_PIXMAP, s.root, x as i16, y as i16, w as u16, h as u16, !0).unwrap().reply().unwrap();
    let bpp = img.data.len() / (w * h) as usize;
    let (sw, sh) = (w as usize * scale, h as usize * scale);
    let mut raw = Vec::with_capacity((sw * 3 + 1) * sh);
    for yy in 0..sh {
        raw.push(0u8);
        for xx in 0..sw {
            let i = ((yy / scale) * w as usize + xx / scale) * bpp;
            raw.extend_from_slice(&[img.data[i + 2], img.data[i + 1], img.data[i]]);
        }
    }
    std::fs::write(out, dictation_linux::draw::png(sw as u32, sh as u32, &raw)).unwrap();
    println!("{} {sw}x{sh}", out.display());
}

// ── clear-selection ─────────────────────────────────────────────────────────────────────────

/// Leave the selection with no owner, as a session that never copied has it.
fn clear_selection(name: &str) {
    use x11rb::protocol::xproto::*;
    let (c, _) = x11rb::connect(None).unwrap();
    let sel = c.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
    c.set_selection_owner(x11rb::NONE, sel, x11rb::CURRENT_TIME).unwrap();
    let owner = c.get_selection_owner(sel).unwrap().reply().unwrap().owner;
    assert_eq!(owner, x11rb::NONE, "{name} still has an owner");
}

// ── copy-while-read ─────────────────────────────────────────────────────────────────────────

/// A program whose person copies again while a delivery is saving its clipboard: owns SELECTION with OLD, and when it is
/// first asked for the text it copies NEW (the same window, a second SetSelectionOwner) and only then answers with
/// OLD. So the copy is always between the delivery's save and its write. Runs until another program copies and leaves.
fn copy_while_read(old: &str, new: &str, selection: &str) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::*;
    use x11rb::protocol::Event;
    use x11rb::wrapper::ConnectionExt as _;
    let (c, screen) = x11rb::connect(None).unwrap();
    let root = c.setup().roots[screen].root;
    let intern = |n: &str| c.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
    let (sel, utf8, targets) = (intern(selection), intern("UTF8_STRING"), intern("TARGETS"));
    let w = c.generate_id().unwrap();
    c.create_window(0, w, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, x11rb::COPY_FROM_PARENT, &CreateWindowAux::new()).unwrap();
    let copy = || {
        c.set_selection_owner(w, sel, x11rb::CURRENT_TIME).unwrap();
        assert_eq!(c.get_selection_owner(sel).unwrap().reply().unwrap().owner, w);
    };
    copy();
    println!("ready");
    let mut copied = false;
    while let Ok(ev) = c.wait_for_event() {
        let Event::SelectionRequest(r) = ev else { continue };
        let mut property = r.property;
        if r.target == targets {
            c.change_property32(PropMode::REPLACE, r.requestor, r.property, AtomEnum::ATOM, &[targets, utf8]).unwrap();
        } else if r.target == utf8 {
            let text = if copied { new } else { old };
            if !copied {
                copy();
                copied = true;
            }
            c.change_property8(PropMode::REPLACE, r.requestor, r.property, utf8, text.as_bytes()).unwrap();
        } else {
            property = x11rb::NONE;
        }
        let answer = SelectionNotifyEvent { response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: r.time, requestor: r.requestor, selection: r.selection, target: r.target, property };
        c.send_event(false, r.requestor, EventMask::NO_EVENT, answer).unwrap();
        c.flush().unwrap();
    }
}

// ── panel ───────────────────────────────────────────────────────────────────────────────────

/// A stand-in for Xfce's top panel (xfce4-panel: a dock across the top, 27 pixels high, stacked above the pill): a
/// dock window across the screen's top, `height` high, with its strut, so the window manager
/// publishes a work area without it and keeps managed windows off it. Runs until killed.
fn panel(height: u32) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::*;
    use x11rb::wrapper::ConnectionExt as _;
    let (c, screen) = x11rb::connect(None).unwrap();
    let s = &c.setup().roots[screen];
    let (root, width) = (s.root, s.width_in_pixels as u32);
    let intern = |n: &str| c.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
    let w = c.generate_id().unwrap();
    c.create_window(x11rb::COPY_DEPTH_FROM_PARENT, w, root, 0, 0, width as u16, height as u16, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x303030)).unwrap();
    c.change_property8(PropMode::REPLACE, w, AtomEnum::WM_CLASS, AtomEnum::STRING, b"testkit-panel\0Testkit-panel\0").unwrap();
    c.change_property8(PropMode::REPLACE, w, AtomEnum::WM_NAME, AtomEnum::STRING, b"testkit panel").unwrap();
    c.change_property32(PropMode::REPLACE, w, intern("_NET_WM_WINDOW_TYPE"), AtomEnum::ATOM, &[intern("_NET_WM_WINDOW_TYPE_DOCK")]).unwrap();
    c.change_property32(PropMode::REPLACE, w, intern("_NET_WM_STRUT"), AtomEnum::CARDINAL, &[0, 0, height, 0]).unwrap();
    c.change_property32(PropMode::REPLACE, w, intern("_NET_WM_STRUT_PARTIAL"), AtomEnum::CARDINAL, &[0, 0, height, 0, 0, 0, 0, 0, 0, width - 1, 0, 0]).unwrap();
    c.map_window(w).unwrap();
    c.flush().unwrap();
    loop {
        if c.wait_for_event().is_err() {
            return;
        }
    }
}

// ── paste-target ────────────────────────────────────────────────────────────────────────────

fn paste_target(class: &str, out: &Path) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::*;
    use x11rb::protocol::Event;
    use x11rb::wrapper::ConnectionExt as _;
    let (c, screen) = x11rb::connect(None).unwrap();
    let root = c.setup().roots[screen].root;
    let intern = |n: &str| c.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
    let (clipboard, utf8, prop) = (intern("CLIPBOARD"), intern("UTF8_STRING"), intern("TESTKIT_PASTE"));
    let w = c.generate_id().unwrap();
    c.create_window(x11rb::COPY_DEPTH_FROM_PARENT, w, root, 100, 200, 400, 120, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0xffffff).event_mask(EventMask::KEY_PRESS | EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY)).unwrap();
    c.change_property8(PropMode::REPLACE, w, AtomEnum::WM_CLASS, AtomEnum::STRING, format!("{class}\0{class}\0").as_bytes()).unwrap();
    c.change_property8(PropMode::REPLACE, w, AtomEnum::WM_NAME, AtomEnum::STRING, b"paste target").unwrap();
    c.map_window(w).unwrap();
    c.flush().unwrap();
    let setup = c.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = c.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
    let per = map.keysyms_per_keycode as usize;
    let v_code = map.keysyms.chunks(per).position(|k| k.first() == Some(&0x76)).map(|i| min + i as u8);
    let mut pending_chord = String::new();
    let _ = std::fs::write(out.with_extension("ready"), b"");
    loop {
        let Ok(ev) = c.wait_for_event() else { return };
        match ev {
            Event::MapNotify(_) => {
                let _ = c.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME);
                let _ = c.flush();
            }
            Event::KeyPress(k) if Some(k.detail) == v_code && u16::from(k.state) & u16::from(KeyButMask::CONTROL) != 0 => {
                pending_chord = if u16::from(k.state) & u16::from(KeyButMask::SHIFT) != 0 { "ctrl+shift+v".into() } else { "ctrl+v".into() };
                c.convert_selection(w, clipboard, utf8, prop, x11rb::CURRENT_TIME).unwrap();
                c.flush().unwrap();
            }
            Event::SelectionNotify(n) if n.property != x11rb::NONE => {
                let r = c.get_property(true, w, prop, AtomEnum::ANY, 0, u32::MAX / 4).unwrap().reply().unwrap();
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(out).unwrap();
                writeln!(f, "{}\t{}", pending_chord, String::from_utf8_lossy(&r.value)).unwrap();
            }
            _ => {}
        }
    }
}

// ── keyboard ────────────────────────────────────────────────────────────────────────────────

/// `--bus N --vendor 0xV --product 0xP --name S --keys C,C`: another device than the default test keyboard (a device
/// profile's device after the packages' hwdb remap: bus 3, 0x2ca3:0x4011, only KEY_PROG1); numbers decimal or 0x hex.
fn keyboard(args: &[String]) {
    let num = |f: &str, d: u16| arg(args, f).map(|v| v.strip_prefix("0x").map(|h| u16::from_str_radix(h, 16).unwrap()).unwrap_or_else(|| v.parse().unwrap())).unwrap_or(d);
    let (bus, vendor, product) = (num("--bus", 6), num("--vendor", 0x1234), num("--product", 0x5678));
    let name = arg(args, "--name").unwrap_or_else(|| "inkwire test keyboard".into());
    let keys: Vec<i32> = arg(args, "--keys").map(|k| k.split(',').map(|c| c.parse().unwrap()).collect()).unwrap_or_else(|| (1..128).collect());
    let fd = unsafe { libc::open(c"/dev/uinput".as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
    assert!(fd >= 0, "/dev/uinput: {}", std::io::Error::last_os_error());
    let ioc = |dir: u64, nr: u64, size: u64| (dir << 30) | (size << 16) | ((b'U' as u64) << 8) | nr;
    unsafe {
        libc::ioctl(fd, ioc(1, 100, 4) as _, 1i32); // UI_SET_EVBIT EV_KEY
        for &code in &keys {
            libc::ioctl(fd, ioc(1, 101, 4) as _, code); // UI_SET_KEYBIT
        }
        let mut setup = [0u8; 92];
        setup[0..2].copy_from_slice(&bus.to_ne_bytes()); // BUS_VIRTUAL (6) by default
        setup[2..4].copy_from_slice(&vendor.to_ne_bytes());
        setup[4..6].copy_from_slice(&product.to_ne_bytes());
        setup[6..8].copy_from_slice(&1u16.to_ne_bytes());
        let name = name.as_bytes();
        setup[8..8 + name.len().min(79)].copy_from_slice(&name[..name.len().min(79)]);
        libc::ioctl(fd, ioc(1, 3, 92) as _, setup.as_ptr()); // UI_DEV_SETUP
        libc::ioctl(fd, ioc(0, 1, 0) as _); // UI_DEV_CREATE
    }
    let emit = |code: u16, value: i32| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let mut b = Vec::with_capacity(48);
        for (typ, c, v) in [(1u16, code, value), (0, 0, 0)] {
            b.extend((now.as_secs() as i64).to_ne_bytes());
            b.extend((now.subsec_micros() as i64).to_ne_bytes());
            b.extend(typ.to_ne_bytes());
            b.extend(c.to_ne_bytes());
            b.extend(v.to_ne_bytes());
        }
        unsafe { libc::write(fd, b.as_ptr().cast(), b.len()) };
    };
    let ms = |m: u64| std::thread::sleep(std::time::Duration::from_millis(m));
    println!("ready");
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let p: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize, d: u64| p.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
        match p.first().copied() {
            Some("tap") => {
                emit(n(1, 56) as u16, 1);
                ms(n(2, 60));
                emit(n(1, 56) as u16, 0);
            }
            Some("double") => {
                let (code, hold, gap) = (n(1, 56) as u16, n(2, 60), n(3, 120));
                emit(code, 1);
                ms(hold);
                emit(code, 0);
                ms(gap);
                emit(code, 1);
                ms(hold);
                emit(code, 0);
            }
            Some("press") => emit(n(1, 0) as u16, 1),
            Some("release") => emit(n(1, 0) as u16, 0),
            Some("sleep") => ms(n(1, 100)),
            Some("quit") | None => break,
            _ => {}
        }
        println!("done {line}");
    }
    unsafe {
        libc::ioctl(fd, ioc(0, 2, 0) as _); // UI_DEV_DESTROY
        libc::close(fd);
    }
}
