//! The dictation lifecycle as a pure state machine (owner's decision 5.1, 2026-11-28): record,
//! transcribe, polish, deliver, cancel, written once for every system. It does no I/O and reads
//! no clock: the shell turns each OS event into an [`Input`], passes the current monotonic time,
//! and carries out the [`Effect`]s it gets back (start the microphone, show the pill, paste,
//! play a cue, set a timer). The pattern is sans-IO ("our protocols are implemented as pure
//! state machines. Even time is abstracted away", Firezone), so every edge case is a unit test
//! on a fake clock: a late or duplicate transcript, a second press while transcribing, a
//! cancel, a refused microphone, a paste that fails because the focus moved, the time limit.
//!
//! Each finished recording becomes a job with its own id. The shell keeps the job's file; the
//! machine says when to transcribe it, polish it, deliver it and delete it, and ignores any
//! answer for a job it no longer has (late, duplicate or cancelled). A new recording may start
//! while earlier jobs are still transcribing, as on Windows since 0.2 (unless
//! [`Settings::concurrent`] is off, as on the first Linux seat, whose Python client ignored a
//! double tap while busy).
//!
//! How a dictation ends decides whether it is polished ([`Finish`]): the Linux seat's Left
//! Alt double tap polishes and its Right Alt types the transcript as spoken, the Mac's ⌥⌥ the
//! same. A plain [`Input::Press`] ends it the settings' way. Two more ways in: an existing
//! recording sent again ([`Input::Submit`]: a retry of a failed upload, a file for a test),
//! and the last transcript polished again or typed raw ([`Input::Redo`]: "reprocess").
//! Failures are a [`Failure`], so each shell says them in its person's language.

use crate::transcriber::{Cause, Error, ErrorKind, VERY_QUIET};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Settings {
    /// A recording stops by itself here (ChatGPT's transcribe takes about 1,400 s at most).
    pub max_seconds: u32,
    /// A shorter recording (a stray press) is thrown away.
    pub min_seconds: f32,
    /// Say so when a recording was too short (the Linux seat); Windows drops it without a word.
    pub tell_too_short: bool,
    /// The pill turns to a warning this many seconds before the limit.
    pub warn_last_seconds: u32,
    /// Polish the transcript before delivering it when the dictation ends the default way
    /// (the Mac's polish step; Windows: off).
    pub polish: bool,
    /// A failed polish delivers the raw transcript (the Mac's backstop); when false, it is a
    /// failure and nothing is typed (the Linux seat: the raw text stays for "reprocess").
    pub polish_fallback_raw: bool,
    /// A new recording may start while earlier jobs are still being worked on.
    pub concurrent: bool,
    /// How long an error stays on the pill.
    pub error_shown: Duration,
    /// Show what was typed for this long after a delivery (None: hide at once).
    pub done_shown: Option<Duration>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { max_seconds: 1380, min_seconds: 0.6, tell_too_short: false, warn_last_seconds: 60, polish: false, polish_fallback_raw: true, concurrent: true, error_shown: Duration::from_secs(6), done_shown: None }
    }
}

pub type Job = u64;

/// How a dictation ends: the settings' way, polished, or the transcript as spoken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Default,
    Polished,
    Raw,
}

/// A polish that did not give text to type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolishFailure {
    /// The transcript the polish was given.
    pub raw: String,
    /// Why, for the log and the pill (never the text).
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// The dictation key: start, or stop and transcribe; the settings decide the polish.
    Press,
    /// Start, or stop with this finish (a double tap of the polished or the raw side).
    Tap(Finish),
    /// Throw the dictation away: the recording, and any answer still to come.
    Cancel,
    MicStarted,
    MicFailed(String),
    /// The recorder stopped and wrote its file (the shell keeps its path).
    RecordingStopped { seconds: f32 },
    RecordingFailed(String),
    /// An existing recording the shell holds is to be transcribed again (a retry, a test file).
    Submit(Finish),
    /// Type a transcript again: polished (the shell knows with which template) or as it is.
    Redo { text: String, polish: bool },
    /// The one-second timer while recording.
    Tick,
    /// The pill's timer ran out (an error or a done message).
    HideTimer,
    Transcribed { job: Job, result: Result<String, Error> },
    Polished { job: Job, result: Result<String, PolishFailure> },
    Delivered { job: Job, result: Result<(), String> },
}

impl Input {
    /// The input's name, for the log (never its text: transcripts stay out of logs).
    pub fn name(&self) -> &'static str {
        match self {
            Input::Press => "a press",
            Input::Tap(_) => "a tap",
            Input::Cancel => "a cancel",
            Input::MicStarted => "the microphone starting",
            Input::MicFailed(_) => "the microphone failing",
            Input::RecordingStopped { .. } => "a finished recording",
            Input::RecordingFailed(_) => "a failed recording",
            Input::Submit(_) => "a recording sent again",
            Input::Redo { .. } => "a transcript typed again",
            Input::Tick => "a tick",
            Input::HideTimer => "the hide timer",
            Input::Transcribed { .. } => "a transcript",
            Input::Polished { .. } => "a polish",
            Input::Delivered { .. } => "a delivery report",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cue {
    Start,
    Stop,
    Error,
}

/// What went wrong, for the shell to say in its person's words ([`Failure::text`] is English).
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Microphone(String),
    Recording(String),
    TooShort { seconds: f32 },
    Transcription(Error),
    Polish(String),
    Paste(String),
}

impl Failure {
    /// The words the English pill shows, the same on every system that has no others.
    pub fn text(&self) -> String {
        match self {
            Failure::Microphone(e) => format!("Microphone: {e}"),
            Failure::Recording(e) => format!("Recording failed: {e}"),
            Failure::TooShort { seconds } => format!("Too short ({seconds:.1} s)"),
            Failure::Transcription(e) => failure_text(e).to_string(),
            Failure::Polish(e) => format!("Polish failed: {e}"),
            Failure::Paste(e) => format!("paste failed: {e}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pill {
    Starting,
    /// Seconds recorded so far; `warning` in the last minute before the limit.
    Recording { seconds: u32, warning: bool },
    Transcribing,
    Polishing,
    /// What was just typed ([`Settings::done_shown`]).
    Done(String),
    Error(Failure),
    Hide,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    StartMic,
    /// Stop the recorder; it answers with `RecordingStopped` or `RecordingFailed`.
    StopMic,
    /// Stop (if recording) and delete the recording that was being made: no job.
    DiscardRecording,
    /// A recording handed in with [`Input::Submit`] was refused (busy): forget it; any recording
    /// in progress goes on.
    RefuseSubmitted,
    /// The recording just stopped (or submitted) is now this job: keep its file under this id.
    NewJob(Job),
    Transcribe(Job),
    Polish { job: Job, text: String },
    Deliver { job: Job, text: String },
    /// The job was cancelled: abort its work in flight (the transcription or polish request's
    /// socket closed, `crate::abort`), so nothing more is sent and nothing comes back. A
    /// [`Effect::DeleteRecording`] for the same job follows.
    Abort(Job),
    /// The job is done or cancelled: delete its file (a redo job has none).
    DeleteRecording(Job),
    /// The job failed: keep its file for a retry.
    KeepRecording(Job),
    Cue(Cue),
    Pill(Pill),
    StartTicks,
    StopTicks,
    HideAfter(Duration),
    Log(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// The microphone is being opened; a press meanwhile is kept and ends the recording as soon
    /// as it is live (the Python client stopped during its start delay too).
    Starting { stop: Option<Finish> },
    Recording { started: Instant },
    Stopping { started: Instant, at: Instant, finish: Finish },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobPhase {
    Transcribing,
    Polishing,
    Delivering,
}

#[derive(Debug, Clone)]
struct JobState {
    id: Job,
    phase: JobPhase,
    polish: bool,
    /// The text being delivered, for the done pill.
    text: String,
}

pub struct Dictation {
    settings: Settings,
    phase: Phase,
    /// One or two at a time: a small list, not a map.
    jobs: Vec<JobState>,
    next_job: Job,
}

/// The words the pill shows for a failed transcription, the same on every system.
pub fn failure_text(e: &Error) -> &'static str {
    match e.kind {
        ErrorKind::NothingHeard if e.cause == Cause::VeryQuiet => VERY_QUIET,
        ErrorKind::NothingHeard => "Nothing heard",
        ErrorKind::SignIn => "ChatGPT sign-in needed",
        ErrorKind::Provider => "ChatGPT unreachable; recording kept",
        ErrorKind::Store => "Sign-in store unavailable; recording kept",
    }
}

impl Dictation {
    pub fn new(settings: Settings) -> Self {
        Dictation { settings, phase: Phase::Idle, jobs: Vec::new(), next_job: 1 }
    }

    /// True while the microphone is (being) opened or records.
    pub fn is_recording(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// Jobs still being transcribed, polished or delivered.
    pub fn outstanding(&self) -> usize {
        self.jobs.len()
    }

    /// Recording or working on a job: what a shell answers "busy" to.
    pub fn busy(&self) -> bool {
        self.is_recording() || !self.jobs.is_empty()
    }

    fn job(&self, job: Job) -> Option<&JobState> {
        self.jobs.iter().find(|j| j.id == job)
    }

    fn set_phase(&mut self, job: Job, phase: JobPhase) {
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == job) {
            j.phase = phase;
        }
    }

    fn end_job(&mut self, job: Job) {
        self.jobs.retain(|j| j.id != job);
    }

    fn new_job(&mut self, phase: JobPhase, polish: bool) -> Job {
        let id = self.next_job;
        self.next_job += 1;
        self.jobs.push(JobState { id, phase, polish, text: String::new() });
        id
    }

    fn polishes(&self, finish: Finish) -> bool {
        match finish {
            Finish::Default => self.settings.polish,
            Finish::Polished => true,
            Finish::Raw => false,
        }
    }

    fn fail(&self, out: &mut Vec<Effect>, failure: Failure) {
        out.push(Effect::Cue(Cue::Error));
        out.push(Effect::Pill(Pill::Error(failure)));
        out.push(Effect::HideAfter(self.settings.error_shown));
    }

    fn quiet_if_done(&self, out: &mut Vec<Effect>) {
        if matches!(self.phase, Phase::Idle) && self.jobs.is_empty() {
            out.push(Effect::Pill(Pill::Hide));
        }
    }

    fn stop(&mut self, started: Instant, now: Instant, finish: Finish, out: &mut Vec<Effect>) {
        self.phase = Phase::Stopping { started, at: now, finish };
        out.push(Effect::StopTicks);
        out.push(Effect::StopMic);
        out.push(Effect::Cue(Cue::Stop));
    }

    fn start(&mut self, out: &mut Vec<Effect>) {
        if !self.settings.concurrent && !self.jobs.is_empty() {
            out.push(Effect::Log("[dictate] a press while the last dictation is still being worked on: ignored".into()));
            return;
        }
        self.phase = Phase::Starting { stop: None };
        // The microphone takes a moment to wake: say so until it is live.
        out.push(Effect::Pill(Pill::Starting));
        out.push(Effect::StartMic);
    }

    fn transcribe_new(&mut self, finish: Finish, out: &mut Vec<Effect>) {
        let polish = self.polishes(finish);
        let job = self.new_job(JobPhase::Transcribing, polish);
        out.push(Effect::NewJob(job));
        out.push(Effect::Pill(Pill::Transcribing));
        out.push(Effect::Transcribe(job));
    }

    fn deliver(&mut self, job: Job, text: String, out: &mut Vec<Effect>) {
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == job) {
            j.phase = JobPhase::Delivering;
            j.text = text.clone();
        }
        out.push(Effect::Deliver { job, text });
    }

    pub fn handle(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let input = match input {
            Input::Press => Input::Tap(Finish::Default),
            other => other,
        };
        match (self.phase, input) {
            // ── The key ──
            (Phase::Idle, Input::Tap(_)) => self.start(&mut out),
            (Phase::Starting { .. }, Input::Tap(finish)) => {
                self.phase = Phase::Starting { stop: Some(finish) };
                out.push(Effect::Log("[dictate] a press while the microphone opens: it stops as soon as it is live".into()));
            }
            (Phase::Stopping { .. }, Input::Tap(_)) => out.push(Effect::Log("[dictate] a press while the microphone closes: ignored".into())),
            (Phase::Recording { started }, Input::Tap(finish)) => self.stop(started, now, finish, &mut out),

            // ── The microphone ──
            (Phase::Starting { stop }, Input::MicStarted) => {
                self.phase = Phase::Recording { started: now };
                out.push(Effect::Log("[dictate] recording started".into()));
                out.push(Effect::Cue(Cue::Start));
                out.push(Effect::Pill(Pill::Recording { seconds: 0, warning: false }));
                out.push(Effect::StartTicks);
                if let Some(finish) = stop {
                    self.stop(now, now, finish, &mut out);
                }
            }
            (Phase::Starting { .. }, Input::MicFailed(e)) => {
                self.phase = Phase::Idle;
                out.push(Effect::Log(format!("[dictate] could not start the microphone: {e}")));
                self.fail(&mut out, Failure::Microphone(e));
            }
            (Phase::Stopping { started, at, finish }, Input::RecordingStopped { seconds }) => {
                self.phase = Phase::Idle;
                let between = at.duration_since(started).as_secs_f32();
                out.push(Effect::Log(format!("[dictate] recording stopped: {seconds:.1} s of audio, {between:.1} s between the presses")));
                if seconds < self.settings.min_seconds {
                    out.push(Effect::DiscardRecording);
                    if self.settings.tell_too_short {
                        self.fail(&mut out, Failure::TooShort { seconds });
                    } else {
                        self.quiet_if_done(&mut out);
                    }
                } else {
                    self.transcribe_new(finish, &mut out);
                }
            }
            (Phase::Stopping { .. }, Input::RecordingFailed(e)) => {
                self.phase = Phase::Idle;
                out.push(Effect::Log(format!("[dictate] recording failed: {e}")));
                self.fail(&mut out, Failure::Recording(e));
            }

            // ── Work that needs no microphone ──
            (Phase::Idle, Input::Submit(finish)) => {
                if !self.settings.concurrent && !self.jobs.is_empty() {
                    out.push(Effect::Log("[dictate] a recording sent again while busy: ignored".into()));
                    out.push(Effect::RefuseSubmitted);
                } else {
                    out.push(Effect::Log("[dictate] a kept recording is sent again".into()));
                    self.transcribe_new(finish, &mut out);
                }
            }
            (Phase::Idle, Input::Redo { text, polish }) => {
                if !self.settings.concurrent && !self.jobs.is_empty() {
                    out.push(Effect::Log("[dictate] a redo while busy: ignored".into()));
                } else if polish {
                    let job = self.new_job(JobPhase::Polishing, true);
                    out.push(Effect::Pill(Pill::Polishing));
                    out.push(Effect::Polish { job, text });
                } else {
                    let job = self.new_job(JobPhase::Delivering, false);
                    self.deliver(job, text, &mut out);
                }
            }
            (_, Input::Submit(_)) => {
                out.push(Effect::Log("[dictate] a recording sent again while recording: ignored".into()));
                out.push(Effect::RefuseSubmitted);
            }

            // ── Time ──
            (Phase::Recording { started }, Input::Tick) => {
                let s = now.duration_since(started).as_secs() as u32;
                let max = self.settings.max_seconds;
                if s >= max {
                    out.push(Effect::Log(format!("[dictate] {max} s reached: stopping")));
                    self.stop(started, now, Finish::Default, &mut out);
                } else {
                    out.push(Effect::Pill(Pill::Recording { seconds: s, warning: max - s <= self.settings.warn_last_seconds }));
                }
            }
            (_, Input::HideTimer) => {
                if matches!(self.phase, Phase::Idle) && self.jobs.is_empty() {
                    out.push(Effect::Pill(Pill::Hide));
                }
            }

            // ── Cancel ──
            (phase, Input::Cancel) => {
                if !matches!(phase, Phase::Idle) {
                    out.push(Effect::StopTicks);
                    out.push(Effect::DiscardRecording);
                }
                for job in std::mem::take(&mut self.jobs) {
                    out.push(Effect::Abort(job.id));
                    out.push(Effect::DeleteRecording(job.id));
                }
                // A recorder still stopping answers later; that answer finds the machine idle.
                self.phase = Phase::Idle;
                out.push(Effect::Log("[dictate] cancelled".into()));
                out.push(Effect::Pill(Pill::Hide));
            }

            // ── A job's answers ──
            (_, Input::Transcribed { job, result }) => match (self.job(job).map(|j| (j.phase, j.polish)), result) {
                (Some((JobPhase::Transcribing, polish)), Ok(text)) => {
                    if polish {
                        self.set_phase(job, JobPhase::Polishing);
                        if !self.is_recording() {
                            out.push(Effect::Pill(Pill::Polishing));
                        }
                        out.push(Effect::Polish { job, text });
                    } else {
                        self.deliver(job, text, &mut out);
                    }
                }
                (Some((JobPhase::Transcribing, _)), Err(e)) => {
                    self.end_job(job);
                    out.push(Effect::Log(format!("[dictate] transcription failed ({:?}): {}; recording kept", e.kind, e.message)));
                    out.push(Effect::KeepRecording(job));
                    self.fail(&mut out, Failure::Transcription(e));
                }
                _ => out.push(Effect::Log(format!("[dictate] a transcript for job {job}, which is not waiting for one: ignored"))),
            },
            (_, Input::Polished { job, result }) => match self.job(job).map(|j| j.phase) {
                Some(JobPhase::Polishing) => match result {
                    Ok(t) => self.deliver(job, t, &mut out),
                    // The Mac's backstop: an unusable polish delivers the raw text.
                    Err(f) if self.settings.polish_fallback_raw => {
                        out.push(Effect::Log(format!("[dictate] polish failed ({}): delivering the raw transcript", f.reason)));
                        self.deliver(job, f.raw, &mut out);
                    }
                    Err(f) => {
                        self.end_job(job);
                        out.push(Effect::Log(format!("[dictate] polish failed ({}): nothing typed, the transcript kept", f.reason)));
                        out.push(Effect::DeleteRecording(job));
                        self.fail(&mut out, Failure::Polish(f.reason));
                    }
                },
                _ => out.push(Effect::Log(format!("[dictate] a polish for job {job}, which is not waiting for one: ignored"))),
            },
            (_, Input::Delivered { job, result }) => match (self.job(job).map(|j| (j.phase, j.text.clone())), result) {
                (Some((JobPhase::Delivering, text)), Ok(())) => {
                    self.end_job(job);
                    out.push(Effect::DeleteRecording(job));
                    match self.settings.done_shown {
                        Some(d) if matches!(self.phase, Phase::Idle) && self.jobs.is_empty() => {
                            out.push(Effect::Pill(Pill::Done(text)));
                            out.push(Effect::HideAfter(d));
                        }
                        _ => self.quiet_if_done(&mut out),
                    }
                }
                (Some((JobPhase::Delivering, _)), Err(e)) => {
                    self.end_job(job);
                    out.push(Effect::Log(format!("[dictate] paste failed: {e}; recording kept")));
                    out.push(Effect::KeepRecording(job));
                    self.fail(&mut out, Failure::Paste(e));
                }
                _ => out.push(Effect::Log(format!("[dictate] a delivery for job {job}, which is not being delivered: ignored"))),
            },

            // A recorder that answers after a cancel: its file is not wanted.
            (Phase::Idle, Input::RecordingStopped { .. }) => {
                out.push(Effect::Log("[dictate] a recording finished after a cancel: discarded".into()));
                out.push(Effect::DiscardRecording);
            }

            // ── Anything else (an answer from a device that is no longer asked) ──
            (_, other) => out.push(Effect::Log(format!("[dictate] {} in this state: ignored", other.name()))),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell for tests: one fake clock, every effect kept.
    struct Shell {
        d: Dictation,
        t0: Instant,
        now: Instant,
    }

    impl Shell {
        fn new(settings: Settings) -> Self {
            let t0 = Instant::now();
            Shell { d: Dictation::new(settings), t0, now: t0 }
        }
        fn at(&mut self, secs: u64) -> &mut Self {
            self.now = self.t0 + Duration::from_secs(secs);
            self
        }
        fn send(&mut self, i: Input) -> Vec<Effect> {
            self.d.handle(i, self.now).into_iter().filter(|e| !matches!(e, Effect::Log(_))).collect()
        }
        /// Press, the microphone starts, and `secs` later press again and the file is written.
        fn record(&mut self, from: u64, secs: u64) -> Vec<Effect> {
            self.at(from).send(Input::Press);
            self.send(Input::MicStarted);
            self.at(from + secs).send(Input::Press);
            self.send(Input::RecordingStopped { seconds: secs as f32 })
        }
    }

    fn ok(t: &str) -> Result<String, Error> {
        Ok(t.into())
    }

    #[test]
    fn a_dictation_from_press_to_paste() {
        let mut s = Shell::new(Settings::default());
        assert_eq!(s.send(Input::Press), vec![Effect::Pill(Pill::Starting), Effect::StartMic]);
        assert_eq!(s.send(Input::MicStarted), vec![Effect::Cue(Cue::Start), Effect::Pill(Pill::Recording { seconds: 0, warning: false }), Effect::StartTicks]);
        assert_eq!(s.at(3).send(Input::Tick), vec![Effect::Pill(Pill::Recording { seconds: 3, warning: false })]);
        assert_eq!(s.at(5).send(Input::Press), vec![Effect::StopTicks, Effect::StopMic, Effect::Cue(Cue::Stop)]);
        assert_eq!(s.send(Input::RecordingStopped { seconds: 4.8 }), vec![Effect::NewJob(1), Effect::Pill(Pill::Transcribing), Effect::Transcribe(1)]);
        assert_eq!(s.send(Input::Transcribed { job: 1, result: ok("hello") }), vec![Effect::Deliver { job: 1, text: "hello".into() }]);
        assert_eq!(s.send(Input::Delivered { job: 1, result: Ok(()) }), vec![Effect::DeleteRecording(1), Effect::Pill(Pill::Hide)]);
        assert_eq!(s.d.outstanding(), 0);
    }

    #[test]
    fn a_stray_press_is_thrown_away_without_a_word() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        s.send(Input::MicStarted);
        s.send(Input::Press);
        assert_eq!(s.send(Input::RecordingStopped { seconds: 0.3 }), vec![Effect::DiscardRecording, Effect::Pill(Pill::Hide)]);
    }

    #[test]
    fn a_late_or_duplicate_transcript_is_ignored() {
        let mut s = Shell::new(Settings::default());
        s.record(0, 5);
        s.send(Input::Transcribed { job: 1, result: ok("first") });
        assert_eq!(s.send(Input::Transcribed { job: 1, result: ok("again") }), vec![], "a duplicate");
        assert_eq!(s.send(Input::Transcribed { job: 9, result: ok("never asked") }), vec![], "an unknown job");
        assert_eq!(s.send(Input::Delivered { job: 1, result: Ok(()) }), vec![Effect::DeleteRecording(1), Effect::Pill(Pill::Hide)]);
        assert_eq!(s.send(Input::Delivered { job: 1, result: Ok(()) }), vec![], "a second delivery report");
    }

    #[test]
    fn a_second_dictation_while_the_first_transcribes_keeps_both_apart() {
        let mut s = Shell::new(Settings::default());
        s.record(0, 5);
        assert_eq!(s.record(6, 4), vec![Effect::NewJob(2), Effect::Pill(Pill::Transcribing), Effect::Transcribe(2)]);
        // The second answers first; the pill stays up for the first.
        s.send(Input::Transcribed { job: 2, result: ok("two") });
        assert_eq!(s.send(Input::Delivered { job: 2, result: Ok(()) }), vec![Effect::DeleteRecording(2)]);
        s.send(Input::Transcribed { job: 1, result: ok("one") });
        assert_eq!(s.send(Input::Delivered { job: 1, result: Ok(()) }), vec![Effect::DeleteRecording(1), Effect::Pill(Pill::Hide)]);
    }

    #[test]
    fn a_press_while_a_new_recording_records_does_not_hide_the_pill_on_an_old_delivery() {
        let mut s = Shell::new(Settings::default());
        s.record(0, 5);
        s.at(6).send(Input::Press);
        s.send(Input::MicStarted);
        s.send(Input::Transcribed { job: 1, result: ok("one") });
        assert_eq!(s.send(Input::Delivered { job: 1, result: Ok(()) }), vec![Effect::DeleteRecording(1)], "still recording: no Hide");
        assert!(s.d.is_recording());
    }

    #[test]
    fn cancel_while_recording_discards_it_and_cancel_while_transcribing_drops_the_answer() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        s.send(Input::MicStarted);
        assert_eq!(s.send(Input::Cancel), vec![Effect::StopTicks, Effect::DiscardRecording, Effect::Pill(Pill::Hide)]);
        assert!(!s.d.is_recording());
        s.record(10, 5);
        assert_eq!(s.send(Input::Cancel), vec![Effect::Abort(1), Effect::DeleteRecording(1), Effect::Pill(Pill::Hide)]);
        assert_eq!(s.send(Input::Transcribed { job: 1, result: ok("too late") }), vec![], "the late answer is dropped, nothing delivered");
    }

    #[test]
    fn cancel_while_polishing_aborts_the_job_and_a_late_polish_types_nothing() {
        let mut s = Shell::new(Settings { polish: true, ..Settings::default() });
        s.record(0, 5);
        assert_eq!(s.send(Input::Transcribed { job: 1, result: ok("raw words") }), vec![Effect::Pill(Pill::Polishing), Effect::Polish { job: 1, text: "raw words".into() }]);
        assert_eq!(s.send(Input::Cancel), vec![Effect::Abort(1), Effect::DeleteRecording(1), Effect::Pill(Pill::Hide)]);
        assert_eq!(s.send(Input::Polished { job: 1, result: Ok("polished".into()) }), vec![], "nothing is delivered");
        assert_eq!(s.send(Input::Polished { job: 1, result: Err(PolishFailure { raw: "raw words".into(), reason: "aborted".into() }) }), vec![], "nor the raw fallback");
        assert!(!s.d.busy());
    }

    #[test]
    fn cancel_while_starting_ignores_the_late_microphone() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        assert_eq!(s.send(Input::Cancel), vec![Effect::StopTicks, Effect::DiscardRecording, Effect::Pill(Pill::Hide)]);
        assert_eq!(s.send(Input::MicStarted), vec![], "no recording pill, no cue");
        assert!(!s.d.is_recording());
    }

    #[test]
    fn a_refused_microphone_says_so_and_returns_to_idle() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        assert_eq!(s.send(Input::MicFailed("access denied".into())), vec![Effect::Cue(Cue::Error), Effect::Pill(Pill::Error(Failure::Microphone("access denied".into()))), Effect::HideAfter(Duration::from_secs(6))]);
        assert_eq!(s.send(Input::HideTimer), vec![Effect::Pill(Pill::Hide)]);
        assert_eq!(s.send(Input::Press), vec![Effect::Pill(Pill::Starting), Effect::StartMic], "the next press tries again");
    }

    #[test]
    fn a_press_while_the_microphone_opens_stops_it_once_live_and_one_while_it_closes_is_ignored() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        assert_eq!(s.send(Input::Press), vec![], "kept, nothing to do yet");
        assert_eq!(s.send(Input::MicStarted), vec![Effect::Cue(Cue::Start), Effect::Pill(Pill::Recording { seconds: 0, warning: false }), Effect::StartTicks, Effect::StopTicks, Effect::StopMic, Effect::Cue(Cue::Stop)]);
        assert_eq!(s.send(Input::RecordingStopped { seconds: 0.0 }), vec![Effect::DiscardRecording, Effect::Pill(Pill::Hide)], "too short: dropped as any stray press");
        s.at(10).send(Input::Press);
        s.send(Input::MicStarted);
        s.at(13).send(Input::Press);
        assert_eq!(s.send(Input::Press), vec![], "the recorder has not answered yet");
    }

    #[test]
    fn a_paste_that_fails_because_the_focus_moved_keeps_the_recording() {
        let mut s = Shell::new(Settings::default());
        s.record(0, 5);
        s.send(Input::Transcribed { job: 1, result: ok("text") });
        let e = s.send(Input::Delivered { job: 1, result: Err("the window changed".into()) });
        assert_eq!(e, vec![Effect::KeepRecording(1), Effect::Cue(Cue::Error), Effect::Pill(Pill::Error(Failure::Paste("the window changed".into()))), Effect::HideAfter(Duration::from_secs(6))]);
    }

    #[test]
    fn each_transcription_failure_has_its_words_and_keeps_the_file() {
        for (kind, words) in [(ErrorKind::NothingHeard, "Nothing heard"), (ErrorKind::SignIn, "ChatGPT sign-in needed"), (ErrorKind::Provider, "ChatGPT unreachable; recording kept"), (ErrorKind::Store, "Sign-in store unavailable; recording kept")] {
            let mut s = Shell::new(Settings::default());
            s.record(0, 5);
            let e = s.send(Input::Transcribed { job: 1, result: Err(Error::new(kind, "x")) });
            assert_eq!(e[0], Effect::KeepRecording(1));
            match &e[2] { Effect::Pill(Pill::Error(f)) => assert_eq!(f.text(), words), other => panic!("{other:?}") }
        }
    }

    #[test]
    fn a_very_quiet_recording_says_so_and_keeps_the_file_as_nothing_heard_does() {
        let mut s = Shell::new(Settings::default());
        s.record(0, 5);
        let e = s.send(Input::Transcribed { job: 1, result: Err(Error::new(ErrorKind::NothingHeard, "x").with_cause(Cause::VeryQuiet)) });
        assert_eq!(e[0], Effect::KeepRecording(1));
        match &e[2] { Effect::Pill(Pill::Error(f)) => assert_eq!(f.text(), "Microphone very quiet: move closer or raise its input volume"), other => panic!("{other:?}") }
    }

    #[test]
    fn the_time_limit_stops_the_recording_and_warns_in_the_last_minute() {
        let mut s = Shell::new(Settings { max_seconds: 120, ..Settings::default() });
        s.send(Input::Press);
        s.send(Input::MicStarted);
        assert_eq!(s.at(59).send(Input::Tick), vec![Effect::Pill(Pill::Recording { seconds: 59, warning: false })]);
        assert_eq!(s.at(61).send(Input::Tick), vec![Effect::Pill(Pill::Recording { seconds: 61, warning: true })]);
        assert_eq!(s.at(120).send(Input::Tick), vec![Effect::StopTicks, Effect::StopMic, Effect::Cue(Cue::Stop)]);
        assert_eq!(s.send(Input::RecordingStopped { seconds: 120.0 }), vec![Effect::NewJob(1), Effect::Pill(Pill::Transcribing), Effect::Transcribe(1)]);
    }

    #[test]
    fn polish_runs_between_transcript_and_paste_and_a_failed_polish_delivers_the_raw_text() {
        let mut s = Shell::new(Settings { polish: true, ..Settings::default() });
        s.record(0, 5);
        assert_eq!(s.send(Input::Transcribed { job: 1, result: ok("um hello") }), vec![Effect::Pill(Pill::Polishing), Effect::Polish { job: 1, text: "um hello".into() }]);
        assert_eq!(s.send(Input::Polished { job: 1, result: Ok("Hello.".into()) }), vec![Effect::Deliver { job: 1, text: "Hello.".into() }]);
        let mut s = Shell::new(Settings { polish: true, ..Settings::default() });
        s.record(0, 5);
        s.send(Input::Transcribed { job: 1, result: ok("um hello") });
        assert_eq!(s.send(Input::Polished { job: 1, result: Err(PolishFailure { raw: "um hello".into(), reason: "x".into() }) }), vec![Effect::Deliver { job: 1, text: "um hello".into() }]);
    }

    #[test]
    fn the_error_pill_stays_while_a_new_recording_runs() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        s.send(Input::MicFailed("busy".into()));
        s.send(Input::Press);
        s.send(Input::MicStarted);
        assert_eq!(s.send(Input::HideTimer), vec![], "recording: the timer must not hide its pill");
    }

    #[test]
    fn a_recorder_that_answers_after_a_cancel_has_its_file_discarded() {
        let mut s = Shell::new(Settings::default());
        s.send(Input::Press);
        s.send(Input::MicStarted);
        s.at(2).send(Input::Press);
        s.send(Input::Cancel);
        assert_eq!(s.send(Input::RecordingStopped { seconds: 2.0 }), vec![Effect::DiscardRecording]);
        assert_eq!(s.d.outstanding(), 0);
    }

    // ── The Linux seat's settings (the Python client's behaviour) ──

    fn seat() -> Settings {
        Settings { max_seconds: 600, polish: true, polish_fallback_raw: false, concurrent: false, tell_too_short: true, error_shown: Duration::from_secs(10), done_shown: Some(Duration::from_millis(2500)), ..Settings::default() }
    }

    #[test]
    fn the_ending_tap_decides_the_polish() {
        let mut s = Shell::new(seat());
        s.send(Input::Tap(Finish::Raw));
        s.send(Input::MicStarted);
        s.at(3).send(Input::Tap(Finish::Raw));
        s.send(Input::RecordingStopped { seconds: 3.0 });
        assert_eq!(s.send(Input::Transcribed { job: 1, result: ok("as spoken") }), vec![Effect::Deliver { job: 1, text: "as spoken".into() }]);
        assert_eq!(s.send(Input::Delivered { job: 1, result: Ok(()) }), vec![Effect::DeleteRecording(1), Effect::Pill(Pill::Done("as spoken".into())), Effect::HideAfter(Duration::from_millis(2500))]);
        assert_eq!(s.send(Input::HideTimer), vec![Effect::Pill(Pill::Hide)]);
        // Started with Right, ended with Left: polished.
        s.at(10).send(Input::Tap(Finish::Raw));
        s.send(Input::MicStarted);
        s.at(13).send(Input::Tap(Finish::Polished));
        s.send(Input::RecordingStopped { seconds: 3.0 });
        assert_eq!(s.send(Input::Transcribed { job: 2, result: ok("um x") }), vec![Effect::Pill(Pill::Polishing), Effect::Polish { job: 2, text: "um x".into() }]);
    }

    #[test]
    fn the_seat_says_a_recording_was_too_short() {
        let mut s = Shell::new(seat());
        s.send(Input::Press);
        s.send(Input::MicStarted);
        s.send(Input::Press);
        assert_eq!(s.send(Input::RecordingStopped { seconds: 0.3 }), vec![Effect::DiscardRecording, Effect::Cue(Cue::Error), Effect::Pill(Pill::Error(Failure::TooShort { seconds: 0.3 })), Effect::HideAfter(Duration::from_secs(10))]);
    }

    #[test]
    fn without_concurrency_a_tap_while_busy_is_ignored() {
        let mut s = Shell::new(seat());
        s.record(0, 5);
        assert_eq!(s.at(6).send(Input::Press), vec![]);
        assert!(!s.d.is_recording());
        assert!(s.d.busy());
        assert_eq!(s.send(Input::Redo { text: "x".into(), polish: false }), vec![]);
    }

    #[test]
    fn a_failed_polish_on_the_seat_types_nothing_and_says_why() {
        let mut s = Shell::new(seat());
        s.record(0, 5);
        s.send(Input::Transcribed { job: 1, result: ok("raw words") });
        let e = s.send(Input::Polished { job: 1, result: Err(PolishFailure { raw: "raw words".into(), reason: "HTTP 502".into() }) });
        assert_eq!(e, vec![Effect::DeleteRecording(1), Effect::Cue(Cue::Error), Effect::Pill(Pill::Error(Failure::Polish("HTTP 502".into()))), Effect::HideAfter(Duration::from_secs(10))]);
        assert!(!s.d.busy());
    }

    #[test]
    fn a_kept_recording_can_be_sent_again_and_a_transcript_redone() {
        let mut s = Shell::new(seat());
        assert_eq!(s.send(Input::Submit(Finish::Default)), vec![Effect::NewJob(1), Effect::Pill(Pill::Transcribing), Effect::Transcribe(1)]);
        s.send(Input::Transcribed { job: 1, result: ok("t") });
        s.send(Input::Polished { job: 1, result: Ok("T.".into()) });
        s.send(Input::Delivered { job: 1, result: Ok(()) });
        assert_eq!(s.send(Input::Redo { text: "t".into(), polish: true }), vec![Effect::Pill(Pill::Polishing), Effect::Polish { job: 2, text: "t".into() }]);
        s.send(Input::Polished { job: 2, result: Ok("T!".into()) });
        assert_eq!(s.send(Input::Delivered { job: 2, result: Ok(()) })[1], Effect::Pill(Pill::Done("T!".into())));
        assert_eq!(s.send(Input::Redo { text: "t".into(), polish: false }), vec![Effect::Deliver { job: 3, text: "t".into() }]);
        // While recording, a submitted file is refused and its copy discarded.
        s.send(Input::Delivered { job: 3, result: Ok(()) });
        s.send(Input::Press);
        assert_eq!(s.send(Input::Submit(Finish::Raw)), vec![Effect::RefuseSubmitted], "the recording in progress is not touched");
    }

    #[test]
    fn the_failure_words_in_english() {
        assert_eq!(Failure::TooShort { seconds: 0.31 }.text(), "Too short (0.3 s)");
        assert_eq!(Failure::Transcription(Error::new(ErrorKind::SignIn, "x")).text(), "ChatGPT sign-in needed");
    }
}
