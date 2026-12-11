//! The matcher's probes, with main.swift's output (`tool/test-recognizer.sh`):
//! `--probe-recognize --from F < events`, `--probe-mac-policy --from F --app B --origin O [--apple]`,
//! `--probe-mac-actions --from F --trigger T [--boundary C]`, `--probe-layout`,
//! `--probe-recognizer-bench [--from F]`, `--probe-snippets --summary [--from F]` (deploy.sh's verify).

use super::layout;
use crate::recognizer::{self as rz, Event, Input, MacAction, Matcher, Start, Table};
use std::io::Read;

fn arg<'a>(a: &'a [String], flag: &str) -> Option<&'a str> {
    let i = a.iter().position(|x| x == flag)?;
    a.get(i + 1).map(String::as_str)
}

fn table(a: &[String]) -> Result<Table, i32> {
    let path = arg(a, "--from").map(std::path::PathBuf::from).unwrap_or_else(|| crate::config::get().snippets_file());
    let text = std::fs::read_to_string(&path).map_err(|_| {
        eprintln!("cannot read {}", path.display());
        2
    })?;
    let (e, mac) = crate::snippets::parse_document(&text).map_err(|e| {
        eprintln!("{} is invalid:\n{}", path.display(), e.join("\n"));
        2
    })?;
    Ok(Table::new(&e, mac, crate::polish::sha256_hex(text.as_bytes())))
}

pub fn recognize(a: &[String]) -> i32 {
    let t = match table(a) {
        Ok(t) => t,
        Err(c) => return c,
    };
    layout::refresh();
    let mut m = Matcher::default();
    let mut last: Option<rz::Fire> = None;
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let trig = |i: usize| t.snippets[i].trigger.iter().collect::<String>();
    let show = |r: rz::Result, ms: i64, last: &mut Option<rz::Fire>| {
        if let Some(c) = r.cancelled {
            println!("cancel {} t={ms}", trig(c));
        }
        match r.event {
            Event::None => {}
            Event::Fire { index, boundary, .. } => {
                let f = t.snippets[index].fire(boundary);
                println!("fire {} t={ms} erase={}{}", trig(index), f.erase, boundary.map(|b| format!(" boundary='{b}'")).unwrap_or_default());
                *last = Some(f);
            }
            Event::Arm { index, deadline, .. } => println!("arm {} t={ms} until={}", trig(index), (deadline * 1000.0).round() as i64),
            Event::FireIfWordStart { index, boundary, .. } => {
                let f = t.snippets[index].fire(Some(boundary));
                println!("fire-if-word-start {} t={ms} erase={} boundary='{boundary}'", trig(index), f.erase);
                *last = Some(f);
            }
        }
    };
    for line in input.split('\n').filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let parts: Vec<&str> = line.splitn(3, ' ').collect();
        let Some(ms_d) = parts.first().and_then(|p| p.parse::<f64>().ok()).filter(|_| parts.len() >= 2) else {
            eprintln!("bad event line: {line}");
            return 2;
        };
        let (ms, tt) = (ms_d as i64, ms_d / 1000.0);
        match parts[1] {
            "tick" => {
                if let Some((i, _)) = m.tick(tt) {
                    println!("fire {} t={ms} erase={}", trig(i), t.snippets[i].erase);
                    last = Some(t.snippets[i].fire(None));
                }
            }
            "own" => m.reset_to(if last.as_ref().is_some_and(|f| f.ends_at_word_start()) { Start::Word } else { Start::MidWord }),
            "type" => {
                let Some(text) = parts.get(2) else {
                    eprintln!("type needs text: {line}");
                    return 2;
                };
                for c in text.chars() {
                    let r = m.observe(Input::Char(c), tt, &t);
                    show(r, ms, &mut last);
                }
            }
            "key" => {
                let f: Vec<&str> = parts.get(2).map(|x| x.split(' ').collect()).unwrap_or_default();
                let Some(kc) = f.first().and_then(|k| k.parse::<u16>().ok()) else {
                    eprintln!("key needs a keycode: {line}");
                    return 2;
                };
                let mut flags = 0u64;
                for (name, bit) in [("shift", rz::SHIFT), ("caps", rz::CAPS), ("cmd", rz::COMMAND)] {
                    if f.contains(&name) {
                        flags |= bit;
                    }
                }
                let mi = rz::match_input(kc, flags, f.contains(&"repeat"), layout::translate);
                let r = m.observe(mi, tt, &t);
                show(r, ms, &mut last);
            }
            "bs" => {
                let r = m.observe(Input::Backspace, tt, &t);
                show(r, ms, &mut last);
            }
            "ret" | "click" => {
                let r = m.observe(Input::Reset(true), tt, &t);
                show(r, ms, &mut last);
            }
            other => {
                eprintln!("bad event kind '{other}' in: {line}");
                return 2;
            }
        }
    }
    0
}

pub fn mac_policy(a: &[String]) -> i32 {
    let t = match table(a) {
        Ok(t) => t,
        Err(c) => return c,
    };
    let (Some(app), Some(origin)) = (arg(a, "--app"), arg(a, "--origin")) else {
        eprintln!("--app and --origin are required");
        return 2;
    };
    match t.mac.decide(app, origin, a.iter().any(|x| x == "--apple")) {
        Ok(()) => println!("deliver"),
        Err(why) => println!("stand-down ({why})"),
    }
    0
}

pub fn mac_actions(a: &[String]) -> i32 {
    let t = match table(a) {
        Ok(t) => t,
        Err(c) => return c,
    };
    let Some(trigger) = arg(a, "--trigger") else {
        eprintln!("--trigger <trigger> is required");
        return 2;
    };
    let Some(s) = t.find(trigger) else {
        eprintln!("no expandable snippet with trigger {trigger}");
        return 2;
    };
    let f = s.fire(arg(a, "--boundary").and_then(|b| b.chars().next()));
    let Some(acts) = rz::mac_actions(&f.steps) else {
        eprintln!("a step key has no Mac keycode");
        return 1;
    };
    println!("erase {}", f.erase);
    for x in acts {
        match x {
            MacAction::Paste(t) => println!("paste {}c", t.chars().count()),
            MacAction::Key(kc, shift) => println!("key {kc}{}", if shift { " shift" } else { "" }),
            MacAction::Delay(d) => println!("delay {d}"),
        }
    }
    0
}

pub fn layout_probe() -> i32 {
    layout::refresh();
    let l = layout::current();
    let shown: Vec<String> = [(0u16, false), (0, true), (21, true), (50, false)].iter().map(|&(kc, sh)| layout::translate(kc, sh, false).map(String::from).unwrap_or_else(|| "nil".into())).collect();
    println!("source={} ime={} a={} A={} shift4={} grave={}", l.source, l.ime, shown[0], shown[1], shown[2], shown[3]);
    0
}

pub fn bench(a: &[String]) -> i32 {
    let t = match table(a) {
        Ok(t) => t,
        Err(c) => return c,
    };
    layout::refresh();
    let mut m = Matcher::default();
    let keys = [0u16, 32, 12, 17, 34, 5, 27, 49, 14, 31, 1, 45];
    let n = 200_000;
    let mut fires = 0;
    let t0 = std::time::Instant::now();
    for i in 0..n {
        let mi = rz::match_input(keys[i % keys.len()], 0, false, layout::translate);
        if m.observe(mi, i as f64 * 0.12, &t).event != Event::None {
            fires += 1;
        }
    }
    println!("match: {:.0} ns/key over {n} keys, {} snippets, {fires} matches", t0.elapsed().as_nanos() as f64 / n as f64, t.snippets.len());
    0
}

/// `--probe-snippets --summary [--from F]` (main.swift's, for deploy.sh's verify step): the table's
/// summary line, the one the daemon logs at a load; exit 1 when the table is empty. The Swift's
/// per-snippet listing (without `--summary`) has no user and is not ported: refused with 64.
pub fn summary(a: &[String]) -> i32 {
    if !a.iter().any(|x| x == "--summary") {
        eprintln!("--probe-snippets takes --summary (the per-snippet listing is not ported)");
        return 64;
    }
    let t = match table(a) {
        Ok(t) => t,
        Err(c) => return c,
    };
    println!("{}", t.summary());
    i32::from(t.is_empty())
}
