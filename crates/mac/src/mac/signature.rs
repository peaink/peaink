//! Whether this program's own code signature holds (item 805), and what to say when it does not.
//!
//! On 2026-12-21 a family Mac refused the microphone without asking: the bare install there was a release app's
//! main executable copied out of its `.app`. The app's signature seals the bundle's Info.plist; alone, the
//! program's embedded Info.plist no longer matches it (`codesign --verify --strict`: "invalid Info.plist (plist or
//! signature have been modified)"), tccd cannot read the signing information (-67030), and macOS answers every
//! microphone request "denied" in the same second, with no question and no switch in System Settings. The only
//! signal was the error cue; the notification did not arrive.
//!
//! The check runs `/usr/bin/codesign --verify --strict` on what macOS judges (the bundle for an app's executable,
//! else the executable) once per process, in a child process: nothing of the Security framework is loaded into the
//! resident, so it costs no memory (Memory first, owner 2026-12-02). The resident runs it off the main thread at
//! start and logs the verdict; the microphone's refusal and `gpt-dictate status` read the same verdict.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use super::run::run_process;

/// The answer for this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The path checked.
    pub path: String,
    /// `None` when the signature holds (or could not be checked: no codesign, a timeout); else the plain words.
    pub problem: Option<String>,
    /// Set when codesign could not give an answer at all (not a verdict on the signature).
    pub unchecked: Option<String>,
}

/// What macOS judges for a program at `exe`: its bundle when it is an app's main executable, else the file.
pub fn target_of(exe: &Path) -> PathBuf {
    super::app_bundle::bundle_of(exe).unwrap_or_else(|| exe.to_path_buf())
}

/// The plain words for a signature that does not hold, from codesign's output (first line: `<path>: <reason>`).
pub fn problem_words(path: &str, codesign_output: &str) -> String {
    // SSoT-OK: parsing codesign's output; an empty first line is a value, not a default.
    let first = codesign_output.lines().next().unwrap_or("").trim();
    let reason = first.strip_prefix(&format!("{path}: ")).unwrap_or(first);
    let reason = if reason.is_empty() { "no reason given" } else { reason };
    let mut s = format!(
        "This copy of {} has a broken code signature ({reason}), so macOS refuses it the microphone without asking and keeps no permission for it.",
        dictation_core::brand::DISPLAY_NAME
    );
    if reason.contains("invalid Info.plist") && !path.ends_with(".app") {
        s.push_str(" It looks like the app's program file copied out of the app: install the app itself.");
    } else {
        s.push_str(" Install it again from its release.");
    }
    s
}

/// The verdict for `path`, by running codesign (the seam for the tests: any path).
pub fn check_path(path: &Path) -> Verdict {
    let p = path.display().to_string();
    let r = run_process("/usr/bin/codesign", &["--verify", "--strict", &p], None, Duration::from_secs(20), None);
    if r.ok() {
        return Verdict { path: p, problem: None, unchecked: None };
    }
    if r.timed_out || r.status < 0 {
        let why = if r.timed_out { "codesign did not answer in 20 s".to_string() } else { r.stderr_text() };
        return Verdict { path: p, problem: None, unchecked: Some(why) };
    }
    let out = r.stderr_text();
    Verdict { problem: Some(problem_words(&p, &out)), path: p, unchecked: None }
}

static V: OnceLock<Verdict> = OnceLock::new();

/// The verdict if it is already worked out (the daemon's start thread does it): what the main thread reads, so a
/// slow codesign never holds it.
pub fn known() -> Option<&'static Verdict> {
    V.get()
}

/// This process's verdict, worked out once (blocks while codesign runs: never on the main thread of the resident).
pub fn check() -> &'static Verdict {
    V.get_or_init(|| match std::env::current_exe().and_then(|e| e.canonicalize()) {
        Ok(exe) => check_path(&target_of(&exe)),
        Err(e) => Verdict { path: String::new(), problem: None, unchecked: Some(format!("this program's path is unknown: {e}")) },
    })
}

/// The verdict as `gpt-dictate status` prints it.
pub fn status_json(v: &Verdict) -> serde_json::Value {
    let mut o = serde_json::json!({"path": v.path, "valid": v.problem.is_none() && v.unchecked.is_none()});
    if let Some(p) = &v.problem {
        o["problem"] = p.clone().into();
    }
    if let Some(u) = &v.unchecked {
        o["unchecked"] = u.clone().into();
    }
    o
}

/// At the resident's start, off the main thread: the verdict in the log, and a notification when it does not hold.
pub fn check_at_start() {
    let _ = std::thread::Builder::new().name("signature-check".into()).spawn(|| {
        let v = check();
        match (&v.problem, &v.unchecked) {
            (Some(p), _) => {
                super::counters::log(&format!("[signature] *** {} does not verify: {p} ***", v.path));
                super::cues::notify("Microphone", p, "dictation-signature", None);
            }
            (None, Some(u)) => super::counters::log(&format!("[signature] not checked ({}): {u}", v.path)),
            (None, None) => super::counters::log(&format!("[signature] {} verifies (codesign --verify --strict)", v.path)),
        }
    });
}

/// What to say when macOS refused the microphone: the broken signature when that is the cause; a refusal that came
/// back faster than anyone can answer (`quick`) means macOS showed no question; else the person said no.
pub fn refusal_words(v: Option<&Verdict>, quick: bool, name: &str) -> String {
    if let Some(p) = v.and_then(|v| v.problem.as_ref()) {
        return p.clone();
    }
    if quick {
        return format!("macOS refused the microphone without showing its question. Check System Settings > Privacy & Security > Microphone > {name}; if {name} is not listed there, install it again from its release.");
    }
    format!("Microphone access was refused. System Settings > Privacy & Security > Microphone > {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_is_the_bundle_for_an_app_executable() {
        let exe = PathBuf::from(format!("/Applications/X.app/Contents/MacOS/{}", dictation_core::brand::identity::NAME));
        assert_eq!(target_of(&exe), PathBuf::from("/Applications/X.app"));
        let bare = PathBuf::from(format!("/u/Library/Application Support/d/{}", dictation_core::brand::identity::NAME));
        assert_eq!(target_of(&bare), bare);
    }

    #[test]
    fn the_copied_out_executable_is_named_in_plain_words() {
        let out = "/u/d/dictation: invalid Info.plist (plist or signature have been modified)\nIn architecture: arm64";
        let w = problem_words("/u/d/dictation", out);
        assert!(w.contains("(invalid Info.plist (plist or signature have been modified))"), "{w}");
        assert!(w.contains("refuses it the microphone without asking"), "{w}");
        assert!(w.contains("copied out of the app: install the app itself"), "{w}");
        assert!(!w.contains("/u/d/dictation:"), "the path is not repeated: {w}");
        // An app whose own seal is broken gets the general advice.
        let a = problem_words("/A/X.app", "/A/X.app: a sealed resource is missing or invalid");
        assert!(a.contains("Install it again from its release") && !a.contains("copied out"), "{a}");
    }

    #[test]
    fn refusal_words_name_the_cause() {
        let bad = Verdict { path: "/x".into(), problem: Some("broken".into()), unchecked: None };
        let good = Verdict { path: "/x".into(), problem: None, unchecked: None };
        assert_eq!(refusal_words(Some(&bad), false, "d"), "broken");
        assert!(refusal_words(Some(&good), true, "d").contains("without showing its question"));
        assert!(refusal_words(None, true, "d").contains("without showing its question"), "not checked yet: the timing alone");
        assert!(refusal_words(Some(&good), false, "d").starts_with("Microphone access was refused."));
    }

    #[test]
    fn status_json_says_valid_only_when_checked_and_holding() {
        let good = Verdict { path: "/x".into(), problem: None, unchecked: None };
        assert_eq!(status_json(&good)["valid"], true);
        let un = Verdict { path: "/x".into(), problem: None, unchecked: Some("no codesign".into()) };
        assert_eq!(status_json(&un)["valid"], false);
        assert_eq!(status_json(&un)["unchecked"], "no codesign");
    }
}
