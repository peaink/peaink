//! Whether this computer can run the local engine, checked before anything is downloaded, in words anyone can read:
//! the processor (the helper is built for x86-64-v3 on Windows and Linux, for Apple silicon on the Mac), the memory,
//! and the free disk space for what is left to fetch.
//!
//! The processor is read here, in the app, with the same features the helper checks before it loads anything
//! (`crates/local-asr/src/main.rs`), so a computer that cannot run it is told so before 850 MB are fetched, not after.
//! Memory and disk come from the shell ([`Facts`]), as for the rest of `local_asr`.

use super::catalog::{human_bytes, Model};
use super::download::MARGIN_BYTES;

/// What the processor can do for the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cpu {
    Ok,
    /// An x86-64 processor without these features (named as the processor's makers name them).
    Lacks(Vec<&'static str>),
    /// A processor no helper is built for.
    Unsupported(&'static str),
}

/// This computer's processor. On x86-64 the x86-64-v3 features the helper is built for (AVX, AVX2, FMA, F16C,
/// BMI2: Intel since Haswell, AMD since Excavator, 2013 to 2015); on an Arm Mac, Apple silicon (Metal).
pub fn this_cpu() -> Cpu {
    #[cfg(target_arch = "x86_64")]
    {
        let need = [
            ("AVX", std::arch::is_x86_feature_detected!("avx")),
            ("AVX2", std::arch::is_x86_feature_detected!("avx2")),
            ("FMA", std::arch::is_x86_feature_detected!("fma")),
            ("F16C", std::arch::is_x86_feature_detected!("f16c")),
            ("BMI2", std::arch::is_x86_feature_detected!("bmi2")),
        ];
        let lacks: Vec<&'static str> = need.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n).collect();
        if lacks.is_empty() {
            Cpu::Ok
        } else {
            Cpu::Lacks(lacks)
        }
    }
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        Cpu::Ok
    }
    #[cfg(not(any(target_arch = "x86_64", all(target_arch = "aarch64", target_os = "macos"))))]
    {
        Cpu::Unsupported("the local speech engine is built for Apple silicon Macs and for 64-bit Intel and AMD processors, not for this one")
    }
}

/// What the shell measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub cpu: Cpu,
    /// Whole GiB, 0 when unknown (then memory is not a reason to refuse).
    pub total_memory_gib: u64,
    /// Free bytes where the model goes, None when unknown.
    pub free_bytes: Option<u64>,
}

/// Memory the computer must have beyond the model's own peak: the system and the apps a person keeps open.
pub const MEMORY_HEADROOM_GIB: u64 = 2;

/// Why this computer cannot run a model now. Each [`Problem::message`] is a sentence a person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    Cpu(Cpu),
    Memory { have_gib: u64, need_gib: u64 },
    Disk { need: u64, free: u64 },
}

impl Problem {
    pub fn message(&self, model: &Model) -> String {
        match self {
            Problem::Cpu(Cpu::Lacks(f)) => format!("This computer's processor cannot run it: it needs a processor with AVX2, FMA and F16C (most made since 2013), and this one lacks {}.", f.join(", ")),
            Problem::Cpu(Cpu::Unsupported(why)) => format!("This computer cannot run it: {why}."),
            Problem::Cpu(Cpu::Ok) => String::new(),
            Problem::Memory { have_gib, need_gib } => format!("This computer has {have_gib} GB of memory, and {} needs a computer with at least {need_gib} GB.", model.label),
            Problem::Disk { need, free } => format!("Not enough room on the disk: it needs {} and {} is free. Make room and try again.", human_bytes(*need), human_bytes(*free)),
        }
    }

    /// Whether the person can fix it on this computer (room on the disk), rather than it never running here.
    pub fn fixable(&self) -> bool {
        matches!(self, Problem::Disk { .. })
    }
}

/// The memory a computer needs for `model`, in whole GiB: its peak while it works, rounded up, plus the headroom.
pub fn memory_needed_gib(model: &Model) -> u64 {
    (model.memory_peak_mib * 1_048_576).div_ceil(1 << 30) + MEMORY_HEADROOM_GIB
}

/// Every reason this computer cannot fetch and run `model` now, given `to_fetch` bytes left to download (the
/// model's remaining files and the helper, if it is not installed). Empty: it can.
pub fn check(model: &Model, facts: &Facts, to_fetch: u64) -> Vec<Problem> {
    let mut out = vec![];
    if facts.cpu != Cpu::Ok {
        out.push(Problem::Cpu(facts.cpu.clone()));
    }
    let need_gib = memory_needed_gib(model);
    if facts.total_memory_gib > 0 && facts.total_memory_gib < need_gib {
        out.push(Problem::Memory { have_gib: facts.total_memory_gib, need_gib });
    }
    if to_fetch > 0 {
        let need = to_fetch + MARGIN_BYTES;
        if let Some(free) = facts.free_bytes.filter(|f| *f < need) {
            out.push(Problem::Disk { need, free });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_asr::catalog::{QWEN3_ASR_0_6B, QWEN3_ASR_1_7B};

    fn facts(cpu: Cpu, gib: u64, free: Option<u64>) -> Facts {
        Facts { cpu, total_memory_gib: gib, free_bytes: free }
    }

    #[test]
    fn a_computer_that_fits_has_no_problem() {
        assert_eq!(check(&QWEN3_ASR_0_6B, &facts(Cpu::Ok, 8, Some(10_000_000_000)), 856_000_000), vec![]);
        assert_eq!(check(&QWEN3_ASR_1_7B, &facts(Cpu::Ok, 8, Some(10_000_000_000)), 2_200_000_000), vec![], "1.7B is offered on 8 GB (with the catalog's warning)");
        assert_eq!(check(&QWEN3_ASR_0_6B, &facts(Cpu::Ok, 0, None), 1), vec![], "unknown memory and disk refuse nothing");
    }

    #[test]
    fn an_old_processor_is_named_plainly() {
        let p = check(&QWEN3_ASR_0_6B, &facts(Cpu::Lacks(vec!["AVX2", "FMA"]), 16, None), 0);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].message(&QWEN3_ASR_0_6B), "This computer's processor cannot run it: it needs a processor with AVX2, FMA and F16C (most made since 2013), and this one lacks AVX2, FMA.");
        assert!(!p[0].fixable());
        let p = check(&QWEN3_ASR_0_6B, &facts(Cpu::Unsupported("no helper for this processor"), 16, None), 0);
        assert_eq!(p[0].message(&QWEN3_ASR_0_6B), "This computer cannot run it: no helper for this processor.");
    }

    #[test]
    fn too_little_memory_and_disk_are_refused_with_the_numbers() {
        assert_eq!(memory_needed_gib(&QWEN3_ASR_0_6B), 4);
        assert_eq!(memory_needed_gib(&QWEN3_ASR_1_7B), 5);
        let p = check(&QWEN3_ASR_1_7B, &facts(Cpu::Ok, 4, Some(100_000_000)), 2_185_000_000);
        assert_eq!(p[0].message(&QWEN3_ASR_1_7B), "This computer has 4 GB of memory, and Qwen3-ASR 1.7B needs a computer with at least 5 GB.");
        assert_eq!(p[1].message(&QWEN3_ASR_1_7B), "Not enough room on the disk: it needs 2.3 GB and 100 MB is free. Make room and try again.");
        assert!(p[1].fixable());
        assert_eq!(check(&QWEN3_ASR_0_6B, &facts(Cpu::Ok, 8, Some(1)), 0), vec![], "nothing left to fetch needs no room");
    }

    #[test]
    fn this_computer_reads_its_own_processor() {
        // Ok exactly when every feature the helper is built for is there (the Rosetta scratch VM has no AVX, the Macs
        // and the gates' x86-64 hosts have them all), and a refusal names what is missing.
        match this_cpu() {
            Cpu::Ok => {}
            Cpu::Lacks(f) => assert!(!f.is_empty() && f.iter().all(|n| ["AVX", "AVX2", "FMA", "F16C", "BMI2"].contains(n))),
            Cpu::Unsupported(why) => assert!(!why.is_empty()),
        }
        #[cfg(target_arch = "x86_64")]
        assert_eq!(this_cpu() == Cpu::Ok, ["avx", "avx2", "fma", "f16c", "bmi2"].iter().all(|f| match *f {
            "avx" => std::arch::is_x86_feature_detected!("avx"),
            "avx2" => std::arch::is_x86_feature_detected!("avx2"),
            "fma" => std::arch::is_x86_feature_detected!("fma"),
            "f16c" => std::arch::is_x86_feature_detected!("f16c"),
            _ => std::arch::is_x86_feature_detected!("bmi2"),
        }));
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert_eq!(this_cpu(), Cpu::Ok);
    }
}
