//! The built-in model catalogue: which local models Tentakit knows how to fetch
//! and run, and where each lives on disk. Pure data plus path math — the actual
//! download lives in [`super::download`] and the runner in [`super::builtin`].
//!
//! Every entry is the same Qwen2 architecture, so one loader
//! ([`candle_transformers`]'s `quantized_qwen2`) serves them all: the 0.5B for
//! latency-critical classification, and the Coder models as free-form `ask`
//! options the user can opt into.

use std::path::{Path, PathBuf};

/// The canonical on-disk filenames inside a model's per-model directory. The
/// GGUF weights and the tokenizer are stored under stable names so the loader
/// need not know which upstream file produced them.
const MODEL_FILE: &str = "model.gguf";
const TOKENIZER_FILE: &str = "tokenizer.json";

/// What a model is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Latency-critical tool routing. The bundled 0.5B fills this and doubles as
    /// the universal `ask` fallback; classification never uses anything else.
    Classify,
    /// Free-form answers. The user may upgrade this to a Coder model.
    Ask,
}

/// One fetchable local model: where to download it, how big it is, and a line of
/// UI copy. `'static` and const-constructed, so the whole catalogue is
/// compile-time data with no allocation.
#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
    /// Stable id: stored in config (`builtin_ask_model = "…"`) and used as the
    /// per-model directory name on disk. Never changes once shipped.
    pub id: &'static str,
    /// Human label for the settings picker.
    pub label: &'static str,
    /// HuggingFace repo holding the GGUF weights.
    pub hf_repo: &'static str,
    /// GGUF filename within [`hf_repo`](ModelSpec::hf_repo).
    pub gguf_file: &'static str,
    /// HuggingFace repo holding `tokenizer.json` — the `-GGUF` repos don't ship
    /// one, so the tokenizer comes from the base instruct repo.
    pub tokenizer_repo: &'static str,
    /// Rough total download size (weights + tokenizer), for a UI estimate.
    pub approx_download_bytes: u64,
    /// Rough resident memory once loaded — advisory, to back a UI hint.
    pub min_ram_bytes: u64,
    /// One line describing the trade-off, shown under the label.
    pub blurb: &'static str,
    /// What this model is for.
    pub role: Role,
}

/// The bundled small model: fast, and the only one classification ever uses.
pub const QWEN2_5_0_5B_INSTRUCT: ModelSpec = ModelSpec {
    id: "qwen2.5-0.5b-instruct",
    label: "Qwen2.5 0.5B Instruct",
    hf_repo: "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
    gguf_file: "qwen2.5-0.5b-instruct-q4_k_m.gguf",
    tokenizer_repo: "Qwen/Qwen2.5-0.5B-Instruct",
    approx_download_bytes: 498_431_677,
    min_ram_bytes: 1_073_741_824,
    blurb: "fast classification",
    role: Role::Classify,
};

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
    role: Role::Ask,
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
    role: Role::Ask,
};

/// Every model the toolkit can fetch, in picker order.
pub const CATALOG: &[ModelSpec] =
    &[QWEN2_5_0_5B_INSTRUCT, QWEN2_5_CODER_3B_INSTRUCT, QWEN2_5_CODER_7B_INSTRUCT];

/// The model classification is pinned to. Latency-critical, so it is never the
/// caller's choice — the runner enforces this internally.
pub const CLASSIFIER: &ModelSpec = &QWEN2_5_0_5B_INSTRUCT;

/// The ask model used when none is selected (or a selected one is unknown or not
/// downloaded): the small bundled model, so `ask` works the moment classify does.
pub const DEFAULT_ASK: &ModelSpec = &QWEN2_5_0_5B_INSTRUCT;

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

    /// The models offered as `ask` choices: the Coder models, plus the bundled
    /// 0.5B (always available as the fallback). In picker order.
    pub fn ask_choices() -> impl Iterator<Item = &'static ModelSpec> {
        CATALOG.iter().filter(|spec| spec.role == Role::Ask || spec.id == DEFAULT_ASK.id)
    }

    /// This model's directory under the shared models `base` dir.
    pub fn dir(&self, base: impl AsRef<Path>) -> PathBuf {
        base.as_ref().join(self.id)
    }

    /// Canonical path to the GGUF weights for this model under `base`.
    pub fn model_path(&self, base: impl AsRef<Path>) -> PathBuf {
        self.dir(base).join(MODEL_FILE)
    }

    /// Canonical path to the tokenizer for this model under `base`.
    pub fn tokenizer_path(&self, base: impl AsRef<Path>) -> PathBuf {
        self.dir(base).join(TOKENIZER_FILE)
    }

    /// Download URL for the GGUF weights.
    pub fn gguf_url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/main/{}", self.hf_repo, self.gguf_file)
    }

    /// Download URL for the tokenizer.
    pub fn tokenizer_url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/main/tokenizer.json", self.tokenizer_repo)
    }

    /// The pre-catalogue on-disk location, when this model shipped before the
    /// per-model layout existed. Only the originally-bundled 0.5B ever lived
    /// flat in the models dir (`<base>/<gguf_file>` + `<base>/tokenizer.json`);
    /// everything else has always used its per-model directory. Used as a
    /// read-only fallback so existing installs are found, never re-downloaded.
    pub(crate) fn legacy_flat_paths(&self, base: &Path) -> Option<(PathBuf, PathBuf)> {
        (self.id == CLASSIFIER.id)
            .then(|| (base.join(self.gguf_file), base.join(TOKENIZER_FILE)))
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
    fn classifier_is_the_small_model() {
        assert_eq!(CLASSIFIER.id, "qwen2.5-0.5b-instruct");
        assert_eq!(CLASSIFIER.role, Role::Classify);
    }

    #[test]
    fn coder_models_are_ask_role() {
        assert_eq!(QWEN2_5_CODER_3B_INSTRUCT.role, Role::Ask);
        assert_eq!(QWEN2_5_CODER_7B_INSTRUCT.role, Role::Ask);
    }

    #[test]
    fn ask_choices_include_coders_and_the_fallback() {
        let ids: Vec<_> = ModelSpec::ask_choices().map(|s| s.id).collect();
        assert!(ids.contains(&"qwen2.5-0.5b-instruct"));
        assert!(ids.contains(&"qwen2.5-coder-3b-instruct"));
        assert!(ids.contains(&"qwen2.5-coder-7b-instruct"));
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

    #[test]
    fn only_the_bundled_model_has_a_legacy_flat_location() {
        let base = Path::new("/models");
        let (m, t) = QWEN2_5_0_5B_INSTRUCT.legacy_flat_paths(base).unwrap();
        assert_eq!(m, Path::new("/models/qwen2.5-0.5b-instruct-q4_k_m.gguf"));
        assert_eq!(t, Path::new("/models/tokenizer.json"));
        assert!(QWEN2_5_CODER_3B_INSTRUCT.legacy_flat_paths(base).is_none());
    }
}
