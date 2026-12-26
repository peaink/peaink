//! The models the local engine offers, each pinned: the repository and revision it is downloaded from, the file's
//! size and SHA-256, and the licence files that travel with it. The words a person reads (download size, memory
//! need) are written here once, for every system's picker.
//!
//! Sources of the numbers (measured on an M3 Max in the maintainers' speech benchmark, round 1b, 2026-12-25): the file
//! sizes and SHA-256 are the files that benchmark measured; "memory while it works" is the peak with the
//! weights in memory (the diagnostic run that copies them in: 1,357 MiB for 0.6B, 2,633 MiB for 1.7B), rounded up,
//! because that is what the computer must find while a dictation is transcribed, whatever share of it the system
//! charges to the app.

/// One file of a model: what is fetched, from where, and what it must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct File {
    /// The file's name in the repository, and on disk.
    pub name: &'static str,
    pub bytes: u64,
    /// Lowercase hex.
    pub sha256: &'static str,
}

/// A model the person may choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// Stable id: settings, the command line and folder names use it.
    pub id: &'static str,
    /// What the picker calls it.
    pub label: &'static str,
    /// The Hugging Face repository and the exact revision every file comes from.
    pub repo: &'static str,
    pub revision: &'static str,
    /// The weights, then the licence files that must sit beside them (Apache-2.0 asks for both).
    pub weights: File,
    pub notices: [File; 2],
    /// The most memory the computer must find while a dictation is transcribed, in MiB (weights in memory).
    pub memory_peak_mib: u64,
    /// Below this much memory the picker warns before the person chooses it, in GiB (0: never). The picker also says
    /// a model with a threshold is for computers with this much memory or more.
    pub warn_below_gib: u64,
    /// The licence of the weights (SPDX).
    pub licence: &'static str,
}

/// The licence and notice files every Qwen3-ASR GGUF repository carries (the LICENSE is the same Apache-2.0 text in
/// both; each NOTICE names its own conversion).
const LICENSE: File = File { name: "LICENSE", bytes: 11358, sha256: "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30" };

pub const QWEN3_ASR_0_6B: Model = Model {
    id: "qwen3-asr-0.6b",
    label: "Qwen3-ASR 0.6B",
    repo: "handy-computer/Qwen3-ASR-0.6B-gguf",
    revision: "7e7c69a577fa2725dfedbe34b5e999336e30a19b",
    weights: File { name: "Qwen3-ASR-0.6B-Q8_0.gguf", bytes: 850_423_456, sha256: "f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8" },
    notices: [LICENSE, File { name: "NOTICE", bytes: 392, sha256: "8ce09c74b1929991d1c775bd21662e2a7a863e9669d2537ddba15b780b138adc" }],
    memory_peak_mib: 1400,
    warn_below_gib: 0,
    licence: "Apache-2.0",
};

pub const QWEN3_ASR_1_7B: Model = Model {
    id: "qwen3-asr-1.7b",
    label: "Qwen3-ASR 1.7B",
    repo: "handy-computer/Qwen3-ASR-1.7B-gguf",
    revision: "0e0a596e3959c3f3f2ab7d443a5b6f0f4a4bba6f",
    weights: File { name: "Qwen3-ASR-1.7B-Q8_0.gguf", bytes: 2_185_030_624, sha256: "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7" },
    notices: [LICENSE, File { name: "NOTICE", bytes: 392, sha256: "0d167723bb72621e2d203810459ac8c1f382cfe252a46ff18b42bb5cd4a3a74c" }],
    memory_peak_mib: 2700,
    warn_below_gib: 16,
    licence: "Apache-2.0",
};

/// Every model, smallest first (the picker's order).
pub const MODELS: [Model; 2] = [QWEN3_ASR_0_6B, QWEN3_ASR_1_7B];

pub fn find(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

impl Model {
    /// Every file of the model, the weights first.
    pub fn files(&self) -> [File; 3] {
        [self.weights, self.notices[0], self.notices[1]]
    }

    /// The pinned URL of one of its files.
    pub fn url(&self, file: &File) -> String {
        format!("https://huggingface.co/{}/resolve/{}/{}", self.repo, self.revision, file.name)
    }

    /// The bytes all its files take on disk.
    pub fn download_bytes(&self) -> u64 {
        self.files().iter().map(|f| f.bytes).sum()
    }

    /// What the picker says about it, in plain words: "Download 811 MB. Needs about 1.4 GB of memory while it works."
    pub fn describe(&self) -> String {
        format!("Download {}. Needs about {} of memory while it works.", human_bytes(self.download_bytes()), human_mib(self.memory_peak_mib))
    }

    /// A warning for a computer with `total_gib` of memory, or None when the model fits.
    pub fn warning(&self, total_gib: u64) -> Option<String> {
        (total_gib < self.warn_below_gib).then(|| {
            format!("This computer has {total_gib} GB of memory. {} may slow other apps while it works; {} is lighter.", self.label, QWEN3_ASR_0_6B.label)
        })
    }
}

/// The model preselected on every computer, whatever its memory: 0.6B. 1.7B is a choice for computers with 16 GB or
/// more, and is never preselected or called recommended until it has been measured on an ordinary Windows or Linux
/// processor (in our busy-machine runs it took about twice as long as 0.6B, which is not a speed result).
pub const DEFAULT: &Model = &QWEN3_ASR_0_6B;

/// Bytes in the units a person reads (decimal, as every system's file manager shows sizes): "811 MB", "2.2 GB".
pub fn human_bytes(b: u64) -> String {
    const MB: f64 = 1_000_000.0;
    let mb = b as f64 / MB;
    if mb < 1000.0 {
        format!("{} MB", mb.round() as u64)
    } else {
        format!("{:.1} GB", mb / 1000.0)
    }
}

pub fn human_mib(mib: u64) -> String {
    let gb = mib as f64 * 1_048_576.0 / 1e9;
    format!("{gb:.1} GB")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pin_is_whole_and_every_url_names_the_revision() {
        // The maintainers' private gate also checks this table against the benchmark's own pins, so a model here that
        // differs from what was measured fails there.
        for m in MODELS {
            assert_eq!(m.revision.len(), 40, "{}", m.id);
            for f in m.files() {
                assert!(f.sha256.len() == 64 && f.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{}", f.name);
                assert_eq!(m.url(&f), format!("https://huggingface.co/{}/resolve/{}/{}", m.repo, m.revision, f.name));
            }
        }
    }

    #[test]
    fn the_words_a_person_reads() {
        assert_eq!(QWEN3_ASR_0_6B.describe(), "Download 850 MB. Needs about 1.5 GB of memory while it works.");
        assert_eq!(QWEN3_ASR_1_7B.describe(), "Download 2.2 GB. Needs about 2.8 GB of memory while it works.");
        assert!(QWEN3_ASR_1_7B.warning(8).unwrap().starts_with("This computer has 8 GB of memory."));
        assert_eq!(QWEN3_ASR_1_7B.warning(16), None);
        assert_eq!(QWEN3_ASR_0_6B.warning(4), None);
    }

    #[test]
    fn the_default_is_0_6b_on_every_computer() {
        assert_eq!(DEFAULT.id, "qwen3-asr-0.6b");
        assert_eq!(QWEN3_ASR_1_7B.warn_below_gib, 16);
        assert_eq!(find("qwen3-asr-1.7b"), Some(&QWEN3_ASR_1_7B));
        assert_eq!(find("whisper"), None);
    }
}
