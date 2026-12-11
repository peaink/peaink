//! libmalloc's space-efficient mode for every process of this binary, chosen by re-executing it once at start.
//!
//! **Why.** At rest after three dictations the resident's default malloc zone held 9.6 MB dirty for 3.4 MB of live
//! allocations (65 % free but dirty, `vmmap -summary`, 2026-12-05): freed blocks stay in the per-CPU magazines, and
//! macOS counts them in the footprint. libmalloc's `MallocSpaceEfficient=1`, "a convenience flag to configure policies
//! usually associated with memory-constrained platforms (iOS) that trade some amount of time efficiency for space
//! efficiency" (libmalloc-812.100.31 `src/malloc.c`), returns them: it turns on aggressive madvise, disables the large
//! cache, leaves nano off on macOS and keeps one medium magazine. Measured on the resident's own dictation probe
//! (12 interleaved runs a side, 2026-12-05): the rest after the third dictation 14.9 →
//! 9.4 MB, the peak 16.1 → 10.1 MB, the pill before any dictation 10.6 → 7.8 MB, the idle resident 7.9 → 5.4 MB.
//!
//! **How.** libmalloc reads its environment once, before `main`, and offers no call to change the mode afterwards.
//! So `ensure` re-executes the binary with the variable set (the same pid, path and code signature, so launchd, TCC
//! and the single-instance lock see one process), and the second image removes it again, so the programs this one
//! starts get the system's default. A caller who sets `MallocSpaceEfficient` itself (0 to measure the default) is
//! left alone. If the exec fails, the process carries on in the default mode.

use std::ffi::OsString;

/// libmalloc's own variable, read from the environment by malloc.c at start (0 or 1).
pub const VAR: &str = "MallocSpaceEfficient";
/// Set only on the re-executed image, so it knows the variable is ours to remove.
pub const MARK: &str = "DICTATION_MALLOC_REEXEC";

/// What `ensure` should do, from the two variables as the process found them.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// The first image: re-execute with `VAR=1` and `MARK=1`.
    Reexec,
    /// The re-executed image: the mode is in force; remove both variables.
    Clean,
    /// The caller chose a mode: leave everything as it is.
    Keep,
}

pub fn step(var: Option<&OsString>, mark: Option<&OsString>) -> Step {
    match (var, mark) {
        (_, Some(_)) => Step::Clean,
        (Some(_), None) => Step::Keep,
        (None, None) => Step::Reexec,
    }
}

/// Call first in `main`, before any thread starts (it edits the environment).
pub fn ensure() {
    match step(std::env::var_os(VAR).as_ref(), std::env::var_os(MARK).as_ref()) {
        Step::Keep => {}
        Step::Clean => {
            std::env::remove_var(MARK);
            std::env::remove_var(VAR);
        }
        Step::Reexec => {
            use std::os::unix::process::CommandExt;
            let mut args = std::env::args_os();
            let Some(arg0) = args.next() else { return };
            let Ok(exe) = std::env::current_exe() else { return };
            let err = std::process::Command::new(exe).arg0(arg0).args(args).env(VAR, "1").env(MARK, "1").exec();
            eprintln!("{}: running with the default malloc mode (re-exec failed: {err})", dictation_core::brand::identity::NAME);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_image_reexecs_second_cleans_and_a_callers_choice_is_kept() {
        let one = OsString::from("1");
        let zero = OsString::from("0");
        assert_eq!(step(None, None), Step::Reexec);
        assert_eq!(step(Some(&one), Some(&one)), Step::Clean);
        assert_eq!(step(Some(&zero), None), Step::Keep);
        assert_eq!(step(Some(&one), None), Step::Keep);
        // a stray mark without the variable still ends in a clean environment, never a loop
        assert_eq!(step(None, Some(&one)), Step::Clean);
    }
}
