//! The built-in model catalogue: which local models Tentakit knows how to fetch
//! and run, and where each lives on disk. Pure data plus path math — the actual
//! download lives in [`super::download`] and the runner in [`super::builtin`].
//!
//! Every entry is the same Qwen2 architecture, so one loader
//! ([`candle_transformers`]'s `quantized_qwen2`) serves them all — the Coder
//! models offered as free-form `ask` options the user can opt into.

use std::path::{Path, PathBuf};

/// The canonical on-disk filenames inside a model's per-model directory. The
/// GGUF weights and the tokenizer are stored under stable names so the loader
/// need not know which upstream file produced them.
const MODEL_FILE: &str = "model.gguf";
const TOKENIZER_FILE: &str = "tokenizer.json";

/// One fetchable local model: where to download it, how big it is, and a line of
/// UI copy. `'static` and const-constructed, so the whole catalogue is
/// compile-time data with no allocation.
#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
    /// Stable id: stored in config (`builtin_ask_model = "…"`) and used as the
    /// per-model directory name on disk. Never changes once shipped.
    pub id: &'static str,
    pub label: &'static str,
    pub hf_repo: &'static str,
    pub gguf_file: &'static str,
    /// HuggingFace repo holding `tokenizer.json` — the `-GGUF` repos don't ship
    /// one, so the tokenizer comes from the base instruct repo.
    pub tokenizer_repo: &'static str,
    pub approx_download_bytes: u64,
    pub min_ram_bytes: u64,
    /// One line describing the trade-off, shown under the label.
    pub blurb: &'static str,
}

/// The balanced ask option — runs comfortably on CPU.
pub const QWEN2_5_CODER_3B_INSTRUCT: ModelSpec = ModelSpec {
    id: "qwen2.5-coder-3b-instruct",
    label: "Qwen2.5 Coder 3B Instruct",
    hf_repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF",
    gguf_file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
    tokenizer_repo: "Qwen/Qwen2.5-Coder-3B-Instruct",
    approx_download_bytes: 2_111_964_445,
    min_ram_bytes: 4_294_967_296,
    blurb: "balanced — fine on CPU",
};

/// The high-quality ask option — best on Apple Silicon (Metal).
pub const QWEN2_5_CODER_7B_INSTRUCT: ModelSpec = ModelSpec {
    id: "qwen2.5-coder-7b-instruct",
    label: "Qwen2.5 Coder 7B Instruct",
    hf_repo: "Qwen/Qwen2.5-Coder-7B-Instruct-GGUF",
    gguf_file: "qwen2.5-coder-7b-instruct-q4_k_m.gguf",
    tokenizer_repo: "Qwen/Qwen2.5-Coder-7B-Instruct",
    approx_download_bytes: 4_690_105_181,
    min_ram_bytes: 8_589_934_592,
    blurb: "best quality — Apple Silicon recommended",
};

/// Every model the toolkit can fetch, in picker order.
pub const CATALOG: &[ModelSpec] = &[QWEN2_5_CODER_3B_INSTRUCT, QWEN2_5_CODER_7B_INSTRUCT];

/// The ask model used when none is selected (or a selected one is unknown): the
/// balanced 3B, so `ask` has a sensible default that runs on CPU.
pub const DEFAULT_ASK: &ModelSpec = &QWEN2_5_CODER_3B_INSTRUCT;

impl ModelSpec {
    /// Look up a spec by its config id. An unknown id falls back to
    /// [`DEFAULT_ASK`] with a stderr warning, so a stale or hand-edited config
    /// degrades to a working model instead of an error.
    pub fn by_id(id: &str) -> &'static ModelSpec {
        match Self::find(id) {
            Some(spec) => spec,
            None => {
                eprintln!(
                    "tentakit: unknown built-in model id {id:?}; using {}",
                    DEFAULT_ASK.id
                );
                DEFAULT_ASK
            }
        }
    }

    /// Look up a spec by id without the fallback, for callers that want to tell
    /// "unknown" apart from "the default".
    pub fn find(id: &str) -> Option<&'static ModelSpec> {
        CATALOG.iter().find(|spec| spec.id == id)
    }

    /// The models offered as `ask` choices — the whole catalogue, in picker order.
    pub fn ask_choices() -> impl Iterator<Item = &'static ModelSpec> {
        CATALOG.iter()
    }

    pub fn dir(&self, base: impl AsRef<Path>) -> PathBuf {
        base.as_ref().join(self.id)
    }

    pub fn model_path(&self, base: impl AsRef<Path>) -> PathBuf {
        self.dir(base).join(MODEL_FILE)
    }

    pub fn tokenizer_path(&self, base: impl AsRef<Path>) -> PathBuf {
        self.dir(base).join(TOKENIZER_FILE)
    }

    pub fn gguf_url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/main/{}", self.hf_repo, self.gguf_file)
    }

    pub fn tokenizer_url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/main/tokenizer.json", self.tokenizer_repo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_id_is_unique_and_resolves() {
        for spec in CATALOG {
            assert!(std::ptr::eq(ModelSpec::by_id(spec.id), ModelSpec::find(spec.id).unwrap()));
            assert_eq!(ModelSpec::by_id(spec.id).id, spec.id);
        }
        // No duplicate ids.
        for (i, a) in CATALOG.iter().enumerate() {
            for b in &CATALOG[i + 1..] {
                assert_ne!(a.id, b.id, "duplicate catalogue id {}", a.id);
            }
        }
    }

    #[test]
    fn unknown_id_falls_back_to_default() {
        let spec = ModelSpec::by_id("does-not-exist");
        assert_eq!(spec.id, DEFAULT_ASK.id);
        assert!(ModelSpec::find("does-not-exist").is_none());
    }

    #[test]
    fn default_ask_is_the_balanced_coder() {
        assert_eq!(DEFAULT_ASK.id, "qwen2.5-coder-3b-instruct");
    }

    #[test]
    fn ask_choices_are_the_whole_catalogue() {
        let ids: Vec<_> = ModelSpec::ask_choices().map(|s| s.id).collect();
        assert_eq!(ids, vec!["qwen2.5-coder-3b-instruct", "qwen2.5-coder-7b-instruct"]);
    }

    #[test]
    fn paths_are_per_model_subdirs() {
        let base = Path::new("/models");
        let spec = &QWEN2_5_CODER_3B_INSTRUCT;
        assert_eq!(spec.dir(base), Path::new("/models/qwen2.5-coder-3b-instruct"));
        assert_eq!(spec.model_path(base), Path::new("/models/qwen2.5-coder-3b-instruct/model.gguf"));
        assert_eq!(
            spec.tokenizer_path(base),
            Path::new("/models/qwen2.5-coder-3b-instruct/tokenizer.json")
        );
    }

    #[test]
    fn urls_follow_huggingface_resolve_layout() {
        assert_eq!(
            QWEN2_5_CODER_3B_INSTRUCT.gguf_url(),
            "https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/main/qwen2.5-coder-3b-instruct-q4_k_m.gguf"
        );
        assert_eq!(
            QWEN2_5_CODER_3B_INSTRUCT.tokenizer_url(),
            "https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct/resolve/main/tokenizer.json"
        );
    }

}
