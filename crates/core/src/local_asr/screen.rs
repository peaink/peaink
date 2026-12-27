//! The engine's screen, the same on macOS, Windows and Linux: what a person reads and what each button does when they
//! choose the speech engine that runs on their own computer (stage 2, 2026-12-25). This is the screen's logic; each
//! shell only draws a [`View`] with its own native controls and calls [`Session::press`], [`Session::select`] and
//! [`Session::tick`]. It runs in a process of its own (the Mac's `--engine-window`, the other systems' `engine-window`),
//! so the resident's memory is the same before the window opens and after it closes.
//!
//! WHAT IT SAYS. A plain name ("Speech on this computer"), the languages its makers list and the one we tested
//! (Mandarin only; no claim against ChatGPT, which is untested for dictation), that recordings stay on the computer
//! and that it works offline once downloaded, and for each size the download (engine and model together), the memory
//! it uses while it works and when it gives that memory back (the helper's idle time, config.toml's `local_idle_s`).
//! 0.6B is preselected on every computer; 1.7B is a choice described as more accurate, for computers with 16 GB or
//! more, and offered on smaller ones with the catalog's warning (owner, 2026-12-25). Nothing is called "recommended
//! for this computer": 1.7B has not been measured on an ordinary Windows or Linux processor.
//!
//! WHAT IT CHECKS FIRST ([`super::fit`]). The processor, the memory and the disk, before anything is fetched; a
//! computer that cannot run it is told why in a sentence, and nothing is downloaded.
//!
//! WHAT IT DOES. Download fetches the helper (when this build downloads one: [`super::helper`]) and then the model, as
//! one progress bar; Cancel and an interruption keep what was fetched, and the button then says "Continue download";
//! a full disk or a broken connection is said plainly. Nothing switches the engine by itself: dictation uses it only
//! after "Use for dictation", and "Stop using it" goes back to the engine used before. Remove ends a running helper,
//! deletes the model's files and says how much room came back (the helper's too when no model is left). An app update
//! that left the helper from an older version shows "Update the helper".

use super::catalog::{self, human_bytes, human_mib, Model, MODELS};
use super::download::{self, Disk, Failure, Fetch, Progress, State};
use super::fit::{self, Cpu, Facts, Problem};
use super::helper::{self, Pin, Status};
use super::setting::Want;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// What the screen needs from the shell.
pub trait Host: Send + Sync {
    /// The models offered, smallest first (the catalog's; the tests give stand-ins with the same ids).
    fn models(&self) -> &'static [Model] {
        &MODELS
    }
    /// `<state folder>/local-asr`.
    fn models_dir(&self) -> PathBuf;
    fn fetch(&self) -> &(dyn Fetch + Sync);
    fn free_bytes(&self, dir: &Path) -> Option<u64>;
    fn total_memory_gib(&self) -> u64;
    fn cpu(&self) -> Cpu {
        fit::this_cpu()
    }
    /// This app's helper pin ([`helper::pin`]), None for a build without one.
    fn helper_pin(&self) -> Option<Pin>;
    /// A helper shipped beside the app (a developer's build, or `DICTATION_LOCAL_ASR_HELPER`): none is downloaded.
    fn helper_beside_app(&self) -> bool;
    /// The model dictation uses now (config.toml's `[engine]` as the dictation reads it), None for another engine.
    fn in_use(&self) -> Option<&'static Model>;
    /// Writes the person's choice ([`super::setting::apply`] on the shell's config.toml).
    fn write_choice(&self, want: Want) -> Result<(), String>;
    /// Ends a running helper (the resident's), so its files can be removed or replaced.
    fn stop_helper(&self);
    /// How long the helper stays loaded after a dictation, in seconds (config.toml's `local_idle_s`:
    /// [`super::choice::idle_s`]).
    fn idle_s(&self) -> u64 {
        super::choice::DEFAULT_IDLE_S
    }
    fn state(&self, m: &Model) -> State {
        download::state(&self.models_dir(), m)
    }
    fn helper_status(&self) -> Status {
        helper::status(&self.models_dir(), self.helper_pin().as_ref())
    }
}

/// What a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Download,
    Cancel,
    UseIt,
    StopUsing,
    Remove,
    UpdateHelper,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Good,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub tone: Tone,
    pub text: String,
}

/// One size the person may pick (a radio button with its lines under it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionView {
    pub title: String,
    pub lines: Vec<String>,
    pub selected: bool,
    pub enabled: bool,
}

impl OptionView {
    /// Everything a screen reader says for it: the title, then each line.
    pub fn spoken(&self) -> String {
        std::iter::once(self.title.as_str()).chain(self.lines.iter().map(String::as_str)).collect::<Vec<_>>().join(". ").replace("..", ".")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressView {
    /// 0.0 to 1.0.
    pub fraction: f64,
    pub words: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButtonView {
    pub action: Action,
    pub label: String,
    pub enabled: bool,
    /// Return presses it.
    pub default: bool,
}

/// Everything the window shows, top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub title: String,
    pub heading: String,
    pub intro: Vec<String>,
    /// The group's name over the sizes ("Size"), for screen readers.
    pub options_label: String,
    pub options: Vec<OptionView>,
    pub progress: Option<ProgressView>,
    pub notice: Option<Notice>,
    pub buttons: Vec<ButtonView>,
}

/// After a press: draw again, or close the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Redraw,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Get(&'static Model),
    UpdateHelper,
}

struct Shared {
    progress: Progress,
    phase: &'static str,
    result: Option<Result<(), Failure>>,
}

struct Job {
    kind: JobKind,
    cancel: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
    handle: Option<std::thread::JoinHandle<()>>,
    seen: Progress,
}

/// The screen's state.
pub struct Session {
    host: Arc<dyn Host>,
    name: String,
    facts: Facts,
    selected: usize,
    job: Option<Job>,
    notice: Option<Notice>,
    /// How the last download ended, when it did not finish (the command line's exit code).
    failure: Option<Failure>,
}

pub const HEADING: &str = "Turn speech into text on this computer";
/// The menu item every system's pill menu shows (only in a build with the feature).
pub const MENU: &str = "Speech on this computer\u{2026}";

fn intro() -> Vec<String> {
    vec![
        "An optional speech engine, Qwen3-ASR, that runs on this computer instead of sending your voice to an online service.".into(),
        "Your recordings stay on this computer. Once it is downloaded, it works without an internet connection.".into(),
        "Its makers list Mandarin, other kinds of Chinese and English among the 30 languages and 22 Chinese dialects it knows. We have tested it on Mandarin only.".into(),
        "Nothing is downloaded unless you choose it here, and you can remove it at any time.".into(),
    ]
}

fn size_title(m: &Model) -> String {
    let plain = if m.id == catalog::QWEN3_ASR_0_6B.id { "Standard" } else { "More accurate" };
    format!("{plain}: {}", m.label)
}

impl Session {
    /// Opens the screen: the size in use, else the catalog's default (0.6B on every computer), is selected; nothing
    /// else.
    pub fn new(host: Arc<dyn Host>, name: &str) -> Session {
        let gib = host.total_memory_gib();
        let facts = Facts { cpu: host.cpu(), total_memory_gib: gib, free_bytes: host.free_bytes(&host.models_dir()) };
        let models = host.models();
        let pick = host.in_use().map(|m| m.id).unwrap_or(catalog::DEFAULT.id);
        let selected = models.iter().position(|m| m.id == pick).unwrap_or(0);
        let mut s = Session { host, name: name.to_string(), facts, selected, job: None, notice: None, failure: None };
        s.notice = s.standing_notice();
        s
    }

    fn model(&self) -> &'static Model {
        &self.host.models()[self.selected]
    }

    /// Whether the helper must be fetched with a model (this build downloads one, and it is not this app's yet).
    fn helper_needed(&self) -> Option<Pin> {
        if self.host.helper_beside_app() {
            return None;
        }
        let pin = self.host.helper_pin()?;
        (self.host.helper_status() != Status::Current).then_some(pin)
    }

    /// No helper can be had: none beside the app, none downloaded, and no pin to fetch one with.
    fn no_helper(&self) -> bool {
        !self.host.helper_beside_app() && self.host.helper_pin().is_none() && !matches!(self.host.helper_status(), Status::Current | Status::Stale { .. })
    }

    fn helper_bytes(&self) -> u64 {
        self.helper_needed().map(|p| helper::to_fetch(&self.host.models_dir(), &p)).unwrap_or(0)
    }

    /// The bytes the person would download for `m` now: the model's remaining files and the helper, if needed.
    fn to_fetch(&self, m: &Model) -> u64 {
        let model_left = match self.host.state(m) {
            State::Ready => 0,
            State::Partial { done, total } => total - done,
            State::Missing => m.download_bytes(),
        };
        model_left + if model_left > 0 || self.helper_needed().is_some() { self.helper_bytes() } else { 0 }
    }

    /// The download size people read for `m`: the whole model and, when needed, the helper with it.
    fn download_size(&self, m: &Model) -> u64 {
        m.download_bytes() + self.helper_needed().map(|p| p.bytes).unwrap_or(0)
    }

    /// The problems that mean this computer can never run `m` (not the disk, which the person can fix).
    fn hard_problems(&self, m: &Model) -> Vec<Problem> {
        fit::check(m, &Facts { free_bytes: None, ..self.facts.clone() }, 0)
    }

    /// The notice the screen shows when nothing just happened: a processor or helper that cannot run, a stale helper.
    fn standing_notice(&self) -> Option<Notice> {
        if let Some(p) = self.hard_problems(self.model()).into_iter().find(|p| matches!(p, Problem::Cpu(_))) {
            return Some(Notice { tone: Tone::Error, text: p.message(self.model()) });
        }
        if self.no_helper() {
            return Some(Notice { tone: Tone::Error, text: "This copy of the app was built without the engine's helper, so it cannot download the engine. Install the app from its official release to use it.".into() });
        }
        match self.host.helper_status() {
            Status::Stale { from } if self.host.helper_pin().is_some() && !self.host.helper_beside_app() => {
                let from = from.map(|v| format!("version {v} of the app")).unwrap_or_else(|| "another version of the app".into());
                let size = self.host.helper_pin().map(|p| human_bytes(p.bytes)).unwrap_or_default();
                Some(Notice { tone: Tone::Warning, text: format!("The engine's helper came with {from}, and this is version {}. Update it ({size}) so they match; until then dictation keeps using the old helper while it still works with this version.", helper::APP_VERSION) })
            }
            Status::Changed => Some(Notice { tone: Tone::Error, text: "The engine's helper has changed since it was downloaded and will not be used. Choose Update the helper to download it again.".into() }),
            _ => None,
        }
    }

    /// What the window shows now.
    pub fn view(&self) -> View {
        let gib = self.facts.total_memory_gib;
        let back = super::choice::idle_words(self.host.idle_s());
        let busy = self.job.is_some();
        let in_use = self.host.in_use().map(|m| m.id);
        let cpu_ok = self.facts.cpu == Cpu::Ok;
        let options = self
            .host
            .models()
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let mut lines = vec![];
                if m.id == catalog::QWEN3_ASR_1_7B.id {
                    lines.push("Makes fewer mistakes in our Mandarin tests, and is slower.".into());
                }
                if m.warn_below_gib > 0 {
                    lines.push(format!("For computers with {} GB of memory or more.", m.warn_below_gib));
                }
                lines.push(format!("Download {}. Uses up to about {} of memory while it turns speech into text, and gives it all back {back}.", human_bytes(self.download_size(m)), human_mib(m.memory_peak_mib)));
                let state = self.host.state(m);
                let used = in_use == Some(m.id);
                lines.push(match state {
                    State::Missing => "Not downloaded.".into(),
                    State::Partial { done, total } => format!("Partly downloaded: {} of {}.", human_bytes(done), human_bytes(total)),
                    State::Ready if used => "Downloaded, and used for dictation.".into(),
                    State::Ready => "Downloaded.".into(),
                });
                if used {
                    lines.push("To remove it, choose Stop using it first.".into());
                }
                let hard = self.hard_problems(m);
                if let Some(p) = hard.iter().find(|p| matches!(p, Problem::Memory { .. })) {
                    lines.push(p.message(m));
                } else if let Some(w) = m.warning(gib) {
                    lines.push(w);
                }
                // A size this computer cannot run stays selectable while it has files on disk, so they can be removed.
                OptionView { title: size_title(m), lines, selected: i == self.selected, enabled: !busy && ((cpu_ok && hard.is_empty()) || state != State::Missing) }
            })
            .collect();
        let progress = self.job.as_ref().map(|j| {
            let p = j.seen;
            let fraction = if p.total == 0 { 0.0 } else { p.done as f64 / p.total as f64 };
            let what = match j.kind {
                JobKind::Get(m) => format!("Downloading {}", m.label),
                JobKind::UpdateHelper => "Downloading the engine's helper".into(),
            };
            let phase = j.shared.lock().map(|s| s.phase).unwrap_or("");
            let pct = (fraction * 100.0).floor() as u64;
            ProgressView { fraction, words: format!("{what}{phase}: {} of {} ({pct} %)", human_bytes(p.done), human_bytes(p.total)) }
        });
        View {
            title: format!("{}: speech on this computer", self.name),
            heading: HEADING.into(),
            intro: intro(),
            options_label: "Size".into(),
            options,
            progress,
            notice: self.notice.clone(),
            buttons: self.buttons(),
        }
    }

    fn buttons(&self) -> Vec<ButtonView> {
        let b = |action, label: String, enabled, default| ButtonView { action, label, enabled, default };
        if self.job.is_some() {
            return vec![b(Action::Cancel, "Cancel download".into(), true, true), b(Action::Close, "Close".into(), true, false)];
        }
        let m = self.model();
        let can_run = self.facts.cpu == Cpu::Ok && self.hard_problems(m).is_empty() && !self.no_helper();
        let in_use = self.host.in_use().is_some_and(|u| u.id == m.id);
        let state = self.host.state(m);
        let stale = self.host.helper_pin().is_some() && !self.host.helper_beside_app() && matches!(self.host.helper_status(), Status::Stale { .. } | Status::Changed);
        let mut out = vec![];
        let mut default_taken = false;
        if stale && state == State::Ready {
            let size = self.host.helper_pin().map(|p| human_bytes(p.bytes)).unwrap_or_default();
            out.push(b(Action::UpdateHelper, format!("Update the helper ({size})"), can_run, can_run));
            default_taken = can_run;
        }
        match state {
            State::Missing => out.push(b(Action::Download, format!("Download ({})", human_bytes(self.to_fetch(m))), can_run, can_run && !default_taken)),
            State::Partial { .. } => {
                out.push(b(Action::Download, format!("Continue download ({} left)", human_bytes(self.to_fetch(m))), can_run, can_run && !default_taken));
                out.push(b(Action::Remove, "Remove".into(), true, false));
            }
            State::Ready if in_use => {
                out.push(b(Action::StopUsing, "Stop using it".into(), true, false));
                out.push(b(Action::Remove, "Remove".into(), false, false));
            }
            State::Ready => {
                out.push(b(Action::UseIt, "Use for dictation".into(), can_run, can_run && !default_taken));
                out.push(b(Action::Remove, "Remove".into(), true, false));
            }
        }
        let any_default = out.iter().any(|x| x.default);
        out.push(b(Action::Close, "Close".into(), true, !any_default));
        out
    }

    /// Selects the model with this id (the command line); false for an id not offered or a size this computer cannot run.
    pub fn select_id(&mut self, id: &str) -> bool {
        let Some(i) = self.host.models().iter().position(|m| m.id == id) else { return false };
        if self.job.is_some() {
            return false;
        }
        // Even a size this computer cannot run: the command line may still remove its files; its own checks refuse
        // the rest ([`Session::cannot_run`]).
        self.selected = i;
        self.notice = self.standing_notice();
        true
    }

    /// Whether the button for `a` is shown and enabled now.
    pub fn can(&self, a: Action) -> bool {
        self.buttons().iter().any(|b| b.action == a && b.enabled)
    }

    /// The notice shown now, if any.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// How the last download ended when it did not finish.
    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// The model selected now.
    pub fn selected(&self) -> &'static Model {
        self.model()
    }

    /// Why this computer cannot run the selected model at all (processor, memory, no helper), if it cannot.
    pub fn cannot_run(&self) -> Option<String> {
        let m = self.model();
        if let Some(p) = self.hard_problems(m).first() {
            return Some(p.message(m));
        }
        self.no_helper().then(|| self.standing_notice().map(|n| n.text).unwrap_or_default())
    }

    /// Whether a download runs (the window keeps a timer for [`Session::tick`] only then).
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// The person picked another size. Refused while a download runs, or for a size this computer cannot run.
    pub fn select(&mut self, i: usize) -> Outcome {
        if self.job.is_some() || i >= self.host.models().len() || i == self.selected {
            return Outcome::Redraw;
        }
        if !self.view().options[i].enabled {
            return Outcome::Redraw;
        }
        self.selected = i;
        self.notice = self.standing_notice();
        Outcome::Redraw
    }

    /// A button was pressed.
    pub fn press(&mut self, a: Action) -> Outcome {
        let enabled = self.buttons().iter().any(|b| b.action == a && b.enabled);
        if !enabled {
            return Outcome::Redraw;
        }
        match a {
            Action::Close => {
                self.close();
                return Outcome::Close;
            }
            Action::Cancel => {
                if let Some(j) = &self.job {
                    j.cancel.store(true, Ordering::Relaxed);
                }
            }
            Action::Download => self.start(JobKind::Get(self.model())),
            Action::UpdateHelper => self.start(JobKind::UpdateHelper),
            Action::UseIt => self.use_it(),
            Action::StopUsing => self.stop_using(),
            Action::Remove => self.remove(),
        }
        Outcome::Redraw
    }

    fn start(&mut self, kind: JobKind) {
        self.facts.free_bytes = self.host.free_bytes(&self.host.models_dir());
        let m = self.model();
        let to_fetch = match kind {
            JobKind::Get(m) => self.to_fetch(m),
            JobKind::UpdateHelper => self.host.helper_pin().map(|p| helper::to_fetch(&self.host.models_dir(), &p)).unwrap_or(0),
        };
        let problems = fit::check(m, &self.facts, to_fetch);
        if let Some(Problem::Disk { need, free }) = problems.iter().find(|p| p.fixable()) {
            self.failure = Some(Failure::DiskFull { need: *need, free: Some(*free) });
        }
        if !problems.is_empty() {
            self.notice = Some(Notice { tone: Tone::Error, text: problems.iter().map(|p| p.message(m)).collect::<Vec<_>>().join(" ") });
            return;
        }
        let helper = match kind {
            JobKind::UpdateHelper => self.host.helper_pin(),
            JobKind::Get(_) => self.helper_needed(),
        };
        let helper_total = helper.as_ref().map(|p| p.bytes).unwrap_or(0);
        let model_total = match kind {
            JobKind::Get(m) => m.download_bytes(),
            JobKind::UpdateHelper => 0,
        };
        let total = helper_total + model_total;
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared { progress: Progress { done: 0, total }, phase: "", result: None }));
        let (host, c, sh) = (self.host.clone(), cancel.clone(), shared.clone());
        let handle = std::thread::Builder::new()
            .name("local-asr-download".into())
            .spawn(move || {
                let models = host.models_dir();
                let free = |d: &Path| host.free_bytes(d);
                let disk = Disk { free_bytes: &free, open_part: &download::open_part_file };
                let set = |done: u64, phase: &'static str| {
                    if let Ok(mut s) = sh.lock() {
                        s.progress = Progress { done, total };
                        s.phase = phase;
                    }
                };
                let mut r = Ok(());
                if let Some(pin) = &helper {
                    host.stop_helper();
                    r = helper::download(&models, pin, host.fetch(), &disk, &c, &mut |p| set(p.done, " (the engine's helper)"));
                }
                if let (Ok(()), JobKind::Get(m)) = (&r, kind) {
                    r = download::download(m, &models, host.fetch(), &disk, &c, &mut |p| set(helper_total + p.done, ""));
                }
                if let Ok(mut s) = sh.lock() {
                    s.result = Some(r);
                }
            })
            .expect("a thread");
        self.notice = None;
        self.job = Some(Job { kind, cancel, shared, handle: Some(handle), seen: Progress { done: 0, total } });
    }

    /// Reads the download's progress; true when the window should draw again.
    pub fn tick(&mut self) -> bool {
        let Some(j) = self.job.as_mut() else { return false };
        let (p, result) = match j.shared.lock() {
            Ok(mut s) => (s.progress, s.result.take()),
            Err(_) => return false,
        };
        let changed = p != j.seen;
        j.seen = p;
        let Some(result) = result else { return changed };
        let mut j = self.job.take().expect("a job");
        if let Some(h) = j.handle.take() {
            let _ = h.join();
        }
        self.facts.free_bytes = self.host.free_bytes(&self.host.models_dir());
        self.failure = result.as_ref().err().cloned();
        self.notice = Some(match (result, j.kind) {
            (Ok(()), JobKind::Get(m)) => Notice { tone: Tone::Good, text: format!("{} is downloaded and checked. Choose Use for dictation to start using it.", m.label) },
            (Ok(()), JobKind::UpdateHelper) => Notice { tone: Tone::Good, text: format!("The engine's helper is updated to match version {} of the app.", helper::APP_VERSION) },
            (Err(Failure::Cancelled), _) => Notice { tone: Tone::Info, text: Failure::Cancelled.message() },
            (Err(f), _) => Notice { tone: Tone::Error, text: f.message() },
        });
        true
    }

    fn use_it(&mut self) {
        let m = self.model();
        let before = self.host.in_use();
        if let Err(why) = self.host.write_choice(Want::Use(m.id)) {
            self.notice = Some(Notice { tone: Tone::Error, text: format!("The choice could not be saved: {why}.") });
            return;
        }
        if self.host.in_use().map(|u| u.id) != Some(m.id) {
            self.notice = Some(Notice { tone: Tone::Error, text: "The choice was saved in config.toml, but another of your settings files chooses the speech engine and wins over it. Look for an [engine] table in your settings folder's other files.".into() });
            return;
        }
        let mut text = format!("Dictation now uses {} on this computer. Your recordings stay on this computer.", m.label);
        if let Some(old) = before.filter(|b| b.id != m.id).and_then(|b| self.host.models().iter().find(|x| x.id == b.id)) {
            if self.host.state(old) == State::Ready {
                text.push_str(&format!(" {} is still downloaded ({}); remove it to free the space.", old.label, human_bytes(old.download_bytes())));
            }
        }
        self.notice = Some(Notice { tone: Tone::Good, text });
    }

    fn stop_using(&mut self) {
        if let Err(why) = self.host.write_choice(Want::StopUsing) {
            self.notice = Some(Notice { tone: Tone::Error, text: format!("The choice could not be saved: {why}.") });
            return;
        }
        if self.host.in_use().is_some() {
            self.notice = Some(Notice { tone: Tone::Error, text: "config.toml no longer chooses this engine, but another of your settings files still does. Look for an [engine] table in your settings folder's other files.".into() });
            return;
        }
        self.notice = Some(Notice { tone: Tone::Info, text: "Dictation no longer uses the engine on this computer; it uses the speech engine it used before. The model stays downloaded until you remove it.".into() });
    }

    fn remove(&mut self) {
        let m = self.model();
        let models = self.host.models_dir();
        self.host.stop_helper();
        let freed_model = download::dir_bytes(&download::model_dir(&models, m));
        if let Err(e) = download::remove(&models, m) {
            self.notice = Some(Notice { tone: Tone::Error, text: format!("{} could not be removed ({e}). Close any program using it and try again.", m.label) });
            return;
        }
        let others_left = self.host.models().iter().any(|o| o.id != m.id && self.host.state(o) != State::Missing);
        let mut freed = freed_model;
        let mut helper_too = false;
        if !others_left && !self.host.helper_beside_app() {
            match helper::remove(&models) {
                Ok(n) => {
                    freed += n;
                    helper_too = n > 0;
                }
                Err(e) => {
                    self.notice = Some(Notice { tone: Tone::Error, text: format!("{} is removed, but the engine's helper could not be ({e}).", m.label) });
                    return;
                }
            }
        }
        self.facts.free_bytes = self.host.free_bytes(&models);
        let with = if helper_too { ", the engine's helper included" } else { "" };
        self.notice = Some(Notice { tone: Tone::Good, text: format!("{} is removed: {} of disk space is free again{with}.", m.label, human_bytes(freed)) });
    }

    /// Ends a running download (what was fetched is kept) and waits for its thread at most 2 s: a read stalled on the
    /// network sees the cancel only when data comes, and the window must close at once; the thread then ends with the
    /// process, the part on disk holding every byte written so far.
    pub fn close(&mut self) {
        if let Some(mut j) = self.job.take() {
            j.cancel.store(true, Ordering::Relaxed);
            if let Some(h) = j.handle.take() {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while !h.is_finished() && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                if h.is_finished() {
                    let _ = h.join();
                }
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// The screens a test identity draws for the record (`--engine-window --demo NAME`): each a real [`Session`] over a
/// host that pretends the disk, memory and processor say so. Nothing is read or written.
pub mod demo {
    use super::*;

    pub const NAMES: &[&str] = &["choose", "choose-8gb-larger", "downloading", "paused", "network-failed", "disk-full", "downloaded", "in-use", "removed", "helper-update", "cannot-run-processor", "cannot-run-memory"];

    /// A download that moves: its job's thread takes the bar from 0 to 100 % in [`LIVE_SECONDS`] and ends as a
    /// finished download, through the same progress, `tick` and redraw as a real one (only the network and the disk
    /// are left out). Not in [`NAMES`], so no picture set includes it; the Linux screen-reader test hears the
    /// window's every-10 % announcement with it.
    pub const LIVE: &str = "downloading-live";
    pub const LIVE_SECONDS: u64 = 12;

    struct DemoHost {
        gib: u64,
        cpu: Cpu,
        states: Mutex<[State; 2]>,
        in_use: Mutex<Option<&'static Model>>,
        helper: Status,
        free: u64,
    }

    struct NoFetch;
    impl Fetch for NoFetch {
        fn get(&self, _: &str, _: u64) -> Result<(u16, Box<dyn std::io::Read + '_>), String> {
            Err("this is a demonstration".into())
        }
    }

    impl Host for DemoHost {
        fn models_dir(&self) -> PathBuf {
            PathBuf::from("/nonexistent/demo")
        }
        fn fetch(&self) -> &(dyn Fetch + Sync) {
            &NoFetch
        }
        fn free_bytes(&self, _: &Path) -> Option<u64> {
            Some(self.free)
        }
        fn total_memory_gib(&self) -> u64 {
            self.gib
        }
        fn cpu(&self) -> Cpu {
            self.cpu.clone()
        }
        fn helper_pin(&self) -> Option<Pin> {
            Some(Pin { asset: "helper".into(), bytes: 9_500_000, sha256: "0".repeat(64) })
        }
        fn helper_beside_app(&self) -> bool {
            false
        }
        fn in_use(&self) -> Option<&'static Model> {
            *self.in_use.lock().unwrap()
        }
        fn write_choice(&self, want: Want) -> Result<(), String> {
            *self.in_use.lock().unwrap() = match want {
                Want::Use(id) => catalog::find(id),
                Want::StopUsing => None,
            };
            Ok(())
        }
        fn stop_helper(&self) {}
        fn state(&self, m: &Model) -> State {
            self.states.lock().unwrap()[MODELS.iter().position(|x| x.id == m.id).unwrap_or(0)]
        }
        fn helper_status(&self) -> Status {
            self.helper.clone()
        }
    }

    /// The named screen, or None for an unknown name.
    pub fn session(name: &str, app: &str) -> Option<Session> {
        let small = catalog::QWEN3_ASR_0_6B.download_bytes();
        let mut h = DemoHost { gib: 16, cpu: Cpu::Ok, states: Mutex::new([State::Missing; 2]), in_use: Mutex::new(None), helper: Status::Missing, free: 200_000_000_000 };
        let mut notice = None;
        let mut select = None;
        let mut job = None;
        match name {
            "choose" => {}
            "choose-8gb-larger" => {
                h.gib = 8;
                select = Some(1);
            }
            "downloading" => {
                h.gib = 8;
                job = Some(312_000_000);
            }
            LIVE => h.gib = 8,
            "paused" => {
                h.states = Mutex::new([State::Partial { done: 312_000_000, total: small }, State::Missing]);
                h.gib = 8;
                notice = Some(Notice { tone: Tone::Info, text: Failure::Cancelled.message() });
            }
            "network-failed" => {
                h.states = Mutex::new([State::Partial { done: 312_000_000, total: small }, State::Missing]);
                h.gib = 8;
                notice = Some(Notice { tone: Tone::Error, text: Failure::Network("the connection was reset".into()).message() });
            }
            "disk-full" => {
                h.gib = 8;
                h.free = 300_000_000;
            }
            "downloaded" => {
                h.gib = 8;
                h.states = Mutex::new([State::Ready, State::Missing]);
                h.helper = Status::Current;
                notice = Some(Notice { tone: Tone::Good, text: format!("{} is downloaded and checked. Choose Use for dictation to start using it.", catalog::QWEN3_ASR_0_6B.label) });
            }
            "in-use" => {
                h.gib = 8;
                h.states = Mutex::new([State::Ready, State::Missing]);
                h.helper = Status::Current;
                *h.in_use.lock().unwrap() = Some(&catalog::QWEN3_ASR_0_6B);
            }
            "removed" => {
                h.gib = 8;
                notice = Some(Notice { tone: Tone::Good, text: format!("{} is removed: {} of disk space is free again, the engine's helper included.", catalog::QWEN3_ASR_0_6B.label, human_bytes(small + 9_500_000)) });
            }
            "helper-update" => {
                h.gib = 8;
                h.states = Mutex::new([State::Ready, State::Missing]);
                h.helper = Status::Stale { from: Some("1.0.0".into()) };
                *h.in_use.lock().unwrap() = Some(&catalog::QWEN3_ASR_0_6B);
            }
            "cannot-run-processor" => h.cpu = Cpu::Lacks(vec!["AVX2", "FMA", "F16C"]),
            "cannot-run-memory" => h.gib = 3,
            _ => return None,
        }
        let mut s = Session::new(Arc::new(h), app);
        if let Some(i) = select {
            s.select(i);
        }
        if name == "disk-full" {
            s.press(Action::Download);
        }
        if let Some(n) = notice {
            s.notice = Some(n);
        }
        if let Some(done) = job {
            let total = small + 9_500_000;
            let shared = Arc::new(Mutex::new(Shared { progress: Progress { done, total }, phase: "", result: None }));
            s.job = Some(Job { kind: JobKind::Get(&catalog::QWEN3_ASR_0_6B), cancel: Arc::new(AtomicBool::new(false)), shared, handle: None, seen: Progress { done, total } });
        }
        if name == LIVE {
            let total = small + 9_500_000;
            let shared = Arc::new(Mutex::new(Shared { progress: Progress { done: 0, total }, phase: "", result: None }));
            let cancel = Arc::new(AtomicBool::new(false));
            let (sh, c) = (shared.clone(), cancel.clone());
            let handle = std::thread::Builder::new()
                .name("demo-download".into())
                .spawn(move || {
                    let mut result = Ok(());
                    for step in 1..=100u64 {
                        std::thread::sleep(std::time::Duration::from_millis(LIVE_SECONDS * 10));
                        if c.load(std::sync::atomic::Ordering::Relaxed) {
                            result = Err(Failure::Cancelled);
                            break;
                        }
                        if let Ok(mut s) = sh.lock() {
                            s.progress = Progress { done: total * step / 100, total };
                        }
                    }
                    if let Ok(mut s) = sh.lock() {
                        s.result = Some(result);
                    }
                })
                .ok();
            s.job = Some(Job { kind: JobKind::Get(&catalog::QWEN3_ASR_0_6B), cancel, shared, handle, seen: Progress { done: 0, total } });
        }
        Some(s)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::local_asr::download::tests::{tiny, Server};
    use crate::local_asr::helper::tests::{pin_of, Release};

    /// A host over scratch folders and an in-memory server; the model is the catalog's id with a tiny body.
    pub(crate) struct T {
        pub cancel: AtomicBool,
        pub models: PathBuf,
        pub config: PathBuf,
        pub list: &'static [Model],
        pub server: Both,
        pub gib: u64,
        pub cpu: Cpu,
        pub free: Mutex<Option<u64>>,
        pub pin: Option<Pin>,
        pub stops: Mutex<u32>,
    }

    /// The release (the helper) and the model server in one.
    pub(crate) struct Both {
        pub model: Server,
        pub release: Release,
        pub hold: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }
    unsafe impl Sync for Both {}

    impl Fetch for Both {
        fn get(&self, url: &str, from: u64) -> Result<(u16, Box<dyn std::io::Read + '_>), String> {
            if let Some(rx) = self.hold.lock().unwrap().take() {
                let _ = rx.recv();
            }
            if url.contains("github.com") {
                self.release.get(url, from)
            } else {
                self.model.get(url, from)
            }
        }
    }

    impl Host for T {
        fn models(&self) -> &'static [Model] {
            self.list
        }
        fn models_dir(&self) -> PathBuf {
            self.models.clone()
        }
        fn fetch(&self) -> &(dyn Fetch + Sync) {
            &self.server
        }
        fn free_bytes(&self, _: &Path) -> Option<u64> {
            *self.free.lock().unwrap()
        }
        fn total_memory_gib(&self) -> u64 {
            self.gib
        }
        fn cpu(&self) -> Cpu {
            self.cpu.clone()
        }
        fn helper_pin(&self) -> Option<Pin> {
            self.pin.clone()
        }
        fn helper_beside_app(&self) -> bool {
            false
        }
        fn in_use(&self) -> Option<&'static Model> {
            let text = std::fs::read_to_string(&self.config).unwrap_or_default();
            let t: toml::Table = text.parse().ok()?;
            super::super::choice::from_extra(&t).ok().flatten().map(|c| c.model)
        }
        fn write_choice(&self, want: Want) -> Result<(), String> {
            super::super::setting::apply(&self.config, want)
        }
        fn stop_helper(&self) {
            *self.stops.lock().unwrap() += 1;
        }
    }

    const W6: &[u8] = b"weights of a tiny stand-in for 0.6B";
    const W17: &[u8] = b"weights of a tiny stand-in for the larger 1.7B";
    const HELPER_BODY: &[u8] = b"the helper program";

    /// Stand-ins with the catalog's ids, sizes of a few bytes.
    fn stand_ins() -> &'static [Model] {
        let a = tiny(&[("w6.gguf", W6), ("LICENSE", b"l"), ("NOTICE", b"n")]);
        let b = tiny(&[("w17.gguf", W17), ("LICENSE", b"l"), ("NOTICE", b"n")]);
        Box::leak(Box::new([Model { weights: a.weights, notices: a.notices, ..catalog::QWEN3_ASR_0_6B }, Model { weights: b.weights, notices: b.notices, ..catalog::QWEN3_ASR_1_7B }]))
    }

    pub(crate) fn host_t(name: &str) -> T {
        let d = std::env::temp_dir().join(format!("dictation-screen-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let ms = stand_ins();
        let mut model = Server::new(&ms[0], &[W6, b"l", b"n"]);
        model.files.extend(Server::new(&ms[1], &[W17, b"l", b"n"]).files);
        let pin = pin_of(HELPER_BODY);
        T {
            cancel: AtomicBool::new(false),
            models: d.join("local-asr"),
            config: d.join("cfg/config.toml"),
            list: ms,
            server: Both { model, release: Release { assets: vec![(pin.clone(), HELPER_BODY.to_vec())], break_after: Default::default(), requests: Default::default() }, hold: Mutex::new(None) },
            gib: 8,
            cpu: Cpu::Ok,
            free: Mutex::new(Some(u64::MAX / 4)),
            pin: Some(pin),
            stops: Mutex::new(0),
        }
    }

    fn host(name: &str) -> (Arc<T>, ()) {
        (Arc::new(host_t(name)), ())
    }

    fn wait(s: &mut Session) {
        for _ in 0..500 {
            s.tick();
            if !s.busy() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the download did not end");
    }

    fn labels(v: &View) -> Vec<(Action, bool)> {
        v.buttons.iter().map(|b| (b.action, b.enabled)).collect()
    }

    #[test]
    fn the_first_screen_says_what_it_is_and_nothing_is_chosen_or_fetched() {
        let (h, _) = host("first");
        let s = Session::new(h.clone(), "App");
        let v = s.view();
        assert_eq!(v.title, "App: speech on this computer");
        assert!(v.intro.iter().any(|p| p.contains("recordings stay on this computer") && p.contains("without an internet connection")));
        assert!(!v.intro.iter().any(|p| p.contains("ChatGPT")), "no claim against ChatGPT");
        assert_eq!(v.options.len(), 2);
        assert!(v.options[0].selected, "0.6B is preselected");
        assert!(!v.options.iter().flat_map(|o| &o.lines).any(|l| l.to_lowercase().contains("recommended")), "nothing is called recommended");
        assert!(v.options[0].lines.iter().any(|l| l.ends_with(". Uses up to about 1.5 GB of memory while it turns speech into text, and gives it all back 5 minutes after your last dictation.")), "{:?}", v.options[0].lines);
        assert!(v.options[1].lines.iter().any(|l| l == "For computers with 16 GB of memory or more."));
        assert!(v.intro.iter().any(|p| p.contains("Its makers list Mandarin") && p.contains("We have tested it on Mandarin only.")));
        assert!(v.options[1].enabled && v.options[1].lines.iter().any(|l| l.starts_with("This computer has 8 GB of memory.")), "1.7B is offered on 8 GB with the warning");
        assert_eq!(v.buttons[0].action, Action::Download);
        assert!(v.buttons[0].default);
        assert_eq!(h.in_use(), None);
        assert!(!h.models.exists(), "opening the screen writes nothing");
    }

    #[test]
    fn download_fetches_helper_and_model_then_use_and_stop_are_the_persons_choice() {
        let (h, _) = host("flow");
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        assert!(s.busy());
        assert_eq!(labels(&s.view()), vec![(Action::Cancel, true), (Action::Close, true)]);
        assert!(s.view().options.iter().all(|o| !o.enabled), "no size change mid-download");
        wait(&mut s);
        assert_eq!(s.view().notice.unwrap().tone, Tone::Good);
        assert_eq!(h.helper_status(), Status::Current, "the helper came with the model");
        assert_eq!(*h.stops.lock().unwrap(), 1);
        assert_eq!(h.in_use(), None, "a download never switches the engine");
        assert_eq!(s.view().buttons[0].action, Action::UseIt);
        s.press(Action::UseIt);
        assert_eq!(h.in_use().map(|m| m.id), Some(catalog::QWEN3_ASR_0_6B.id));
        assert!(s.view().notice.unwrap().text.starts_with("Dictation now uses Qwen3-ASR 0.6B on this computer."));
        assert_eq!(h.state(&h.list[0]), State::Ready);
        assert_eq!(labels(&s.view()), vec![(Action::StopUsing, true), (Action::Remove, false), (Action::Close, true)]);
        s.press(Action::Remove);
        assert_eq!(h.state(&h.list[0]), State::Ready, "Remove is refused while it is used");
        s.press(Action::StopUsing);
        assert_eq!(h.in_use(), None);
        assert_eq!(std::fs::read_to_string(&h.config).unwrap(), "", "stop using leaves config.toml as it was");
    }

    #[test]
    fn remove_deletes_the_files_and_says_how_much_room_came_back() {
        let (h, _) = host("remove");
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        wait(&mut s);
        let stops = *h.stops.lock().unwrap();
        s.press(Action::Remove);
        assert_eq!(*h.stops.lock().unwrap(), stops + 1, "a running helper is ended first");
        let n = s.view().notice.unwrap();
        assert_eq!(n.tone, Tone::Good);
        assert!(n.text.starts_with("Qwen3-ASR 0.6B is removed: ") && n.text.ends_with("of disk space is free again, the engine's helper included."), "{}", n.text);
        assert_eq!(h.state(&h.list[0]), State::Missing);
        assert_eq!(h.helper_status(), Status::Missing);
        assert_eq!(download::dir_bytes(&h.models), 0);
    }

    #[test]
    fn cancel_keeps_the_part_and_the_button_continues_it() {
        let (h, _) = host("cancel");
        let (tx, rx) = std::sync::mpsc::channel();
        *h.server.hold.lock().unwrap() = Some(rx);
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        s.press(Action::Cancel);
        tx.send(()).unwrap();
        wait(&mut s);
        let n = s.view().notice.unwrap();
        assert_eq!((n.tone, n.text.as_str()), (Tone::Info, Failure::Cancelled.message().as_str()));
        s.press(Action::Download);
        wait(&mut s);
        assert_eq!(h.state(&h.list[0]), State::Ready);
    }

    #[test]
    fn closing_mid_download_returns_at_once_even_when_the_network_stalls() {
        let (h, _) = host("stall");
        let (_tx, rx) = std::sync::mpsc::channel::<()>();
        *h.server.hold.lock().unwrap() = Some(rx);
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        assert!(s.busy());
        let t0 = std::time::Instant::now();
        assert_eq!(s.press(Action::Close), Outcome::Close);
        assert!(t0.elapsed() < std::time::Duration::from_secs(3), "{:?}", t0.elapsed());
        assert!(!s.busy());
    }

    #[test]
    fn a_broken_connection_is_said_plainly_and_a_retry_resumes() {
        let (h, _) = host("network");
        *h.server.model.break_after.borrow_mut() = Some(10);
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        wait(&mut s);
        let n = s.view().notice.unwrap();
        assert_eq!(n.tone, Tone::Error);
        assert!(n.text.starts_with("The download stopped (") && n.text.ends_with("try again to continue."), "{}", n.text);
        assert!(matches!(h.state(&h.list[0]), State::Partial { .. }));
        assert!(s.view().buttons[0].label.starts_with("Continue download ("), "{:?}", s.view().buttons[0]);
        s.press(Action::Download);
        wait(&mut s);
        assert_eq!(h.state(&h.list[0]), State::Ready);
    }

    #[test]
    fn a_full_disk_is_refused_before_anything_is_fetched() {
        let (h, _) = host("full");
        *h.free.lock().unwrap() = Some(1000);
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        assert!(!s.busy());
        let n = s.view().notice.unwrap();
        assert_eq!(n.tone, Tone::Error);
        assert!(n.text.starts_with("Not enough room on the disk: it needs "), "{}", n.text);
        assert!(h.server.release.requests.borrow().is_empty() && h.server.model.requests.borrow().is_empty());
    }

    #[test]
    fn a_damaged_download_is_named_and_deleted() {
        let mut t = host_t("damaged");
        let url = t.list[0].url(&t.list[0].weights);
        t.server.model.files.insert(url, b"weights of a tiny stand-in for 0.6X".to_vec());
        let h = Arc::new(t);
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        wait(&mut s);
        let n = s.view().notice.unwrap();
        assert_eq!(n.tone, Tone::Error);
        assert!(n.text.contains("was damaged and has been deleted"), "{}", n.text);
    }

    #[test]
    fn a_computer_that_cannot_run_it_is_told_why_and_offered_nothing() {
        let (h, _) = host("cpu");
        let h = Arc::new(T { cpu: Cpu::Lacks(vec!["AVX2"]), ..Arc::try_unwrap(h).ok().unwrap() });
        let s = Session::new(h.clone(), "App");
        let v = s.view();
        let n = v.notice.unwrap();
        assert_eq!(n.tone, Tone::Error);
        assert!(n.text.starts_with("This computer's processor cannot run it"), "{}", n.text);
        assert!(v.options.iter().all(|o| !o.enabled));
        assert!(!v.buttons.iter().any(|b| b.action == Action::Download && b.enabled));
        let (h, _) = host("mem");
        let h = Arc::new(T { gib: 4, ..Arc::try_unwrap(h).ok().unwrap() });
        let mut s = Session::new(h.clone(), "App");
        let v = s.view();
        assert!(v.options[0].enabled, "0.6B runs on 4 GB");
        assert!(!v.options[1].enabled && v.options[1].lines.iter().any(|l| l == "This computer has 4 GB of memory, and Qwen3-ASR 1.7B needs a computer with at least 5 GB."));
        s.select(1);
        assert!(s.view().options[0].selected, "a size the computer cannot run cannot be picked");
    }

    #[test]
    fn switching_sizes_downloads_the_other_and_names_the_one_left_behind() {
        let (h, _) = host("switch");
        let larger = h.list[1];
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        wait(&mut s);
        s.press(Action::UseIt);
        s.select(1);
        let v = s.view();
        assert!(v.options[1].selected);
        assert_eq!(v.buttons[0].action, Action::Download, "the larger size is not downloaded yet");
        assert_eq!(s.to_fetch(&larger), larger.download_bytes(), "the helper is already in place: only the model is left to fetch");
        assert_eq!(h.in_use().map(|m| m.id), Some(catalog::QWEN3_ASR_0_6B.id), "selecting a size changes nothing");
        s.press(Action::Download);
        wait(&mut s);
        s.press(Action::UseIt);
        assert_eq!(h.in_use().map(|m| m.id), Some(catalog::QWEN3_ASR_1_7B.id));
        assert!(s.view().notice.unwrap().text.contains("Qwen3-ASR 0.6B is still downloaded"), "{:?}", s.view().notice);
    }

    #[test]
    fn a_helper_from_an_older_app_is_offered_as_an_update() {
        let (h, _) = host("stale");
        let mut s = Session::new(h.clone(), "App");
        s.press(Action::Download);
        wait(&mut s);
        drop(s);
        let newer = pin_of(b"the helper of the next version");
        let h2 = Arc::new(T { pin: Some(newer.clone()), ..Arc::try_unwrap(h).ok().unwrap() });
        let mut s = Session::new(h2.clone(), "App");
        let v = s.view();
        let n = v.notice.unwrap();
        assert_eq!(n.tone, Tone::Warning);
        assert!(n.text.starts_with(&format!("The engine's helper came with version {} of the app", helper::APP_VERSION)), "{}", n.text);
        assert_eq!(v.buttons[0].action, Action::UpdateHelper);
        assert!(v.buttons[0].default);
        // The release has no asset for the newer pin: the update fails with the server's answer, plainly.
        s.press(Action::UpdateHelper);
        wait(&mut s);
        assert_eq!(s.view().notice.unwrap().text, "The download server answered HTTP 404. Try again later.");
    }

    #[test]
    fn a_build_without_a_helper_says_so_instead_of_offering_a_download() {
        let (h, _) = host("nopin");
        let h = Arc::new(T { pin: None, ..Arc::try_unwrap(h).ok().unwrap() });
        let s = Session::new(h, "App");
        let v = s.view();
        assert!(v.notice.unwrap().text.starts_with("This copy of the app was built without the engine's helper"));
        assert!(!v.buttons.iter().any(|b| b.action == Action::Download && b.enabled));
    }

    #[test]
    fn every_demonstration_screen_draws() {
        for n in demo::NAMES {
            let s = demo::session(n, "App").unwrap_or_else(|| panic!("{n}"));
            let v = s.view();
            assert!(!v.buttons.is_empty(), "{n}");
            assert!(v.buttons.iter().filter(|b| b.default).count() <= 1, "{n}: one default button at most");
        }
        assert!(demo::session("downloading", "App").unwrap().view().progress.is_some());
        assert!(demo::session("disk-full", "App").unwrap().view().notice.unwrap().text.starts_with("Not enough room"));
        assert!(demo::session("nope", "App").is_none());
        assert!(!demo::NAMES.contains(&demo::LIVE), "the live download stays out of the picture sets");
        // The live download moves on its own thread: after a few of its steps the bar is past 0.
        let mut live = demo::session(demo::LIVE, "App").unwrap();
        let start = live.view().progress.unwrap().fraction;
        std::thread::sleep(std::time::Duration::from_millis(demo::LIVE_SECONDS * 10 * 5));
        assert!(live.tick(), "the bar moved");
        assert!(live.view().progress.unwrap().fraction > start);
    }
}
