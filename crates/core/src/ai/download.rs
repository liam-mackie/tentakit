//! Fetches a catalogue model's weights and tokenizer into a per-model directory
//! under a caller-provided models dir. Blocking and streaming, with a progress
//! callback the UI can throttle. Each file is written to a `.part` sibling and
//! renamed on success, so a half-finished download never looks complete; a
//! `.part` resumes via an HTTP Range request when possible.
//!
//! Layout: `<models_dir>/<model-id>/model.gguf` + `tokenizer.json`. The
//! originally-bundled 0.5B once lived flat in `<models_dir>`; those files are
//! still found in place (see [`resolve`]) so existing installs are never
//! re-downloaded.

use super::catalog::{self, ModelSpec};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// Which of a model's two files a progress update refers to. The variant names
/// are deliberately generic (a model, a tokenizer) — the actual on-disk names
/// come from the [`ModelSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asset {
    Model,
    Tokenizer,
}

impl Asset {
    /// Path (relative to the models dir) of this asset for the bundled 0.5B —
    /// the model the legacy [`download_all`] surface targets. Kept for the app's
    /// existing model-management code, which joins it onto the models dir to
    /// locate or delete files; new code should use [`ModelSpec`] paths directly.
    pub fn filename(self) -> &'static str {
        match self {
            Asset::Model => "qwen2.5-0.5b-instruct/model.gguf",
            Asset::Tokenizer => "qwen2.5-0.5b-instruct/tokenizer.json",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("network error (are you offline?): {0}")]
    Network(String),
    #[error("server returned HTTP {0}")]
    Http(u16),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

/// Chunk size for streaming; also the progress-callback cadence.
const CHUNK: usize = 64 * 1024;

/// Download `spec`'s weights and tokenizer into their per-model directory under
/// `dir`. `progress` is called as bytes arrive with `(asset, bytes_done,
/// total_bytes)`; `total` is `None` if the server withheld a length. A model
/// already present on disk (per [`is_ready`], including the legacy flat layout)
/// is a no-op — nothing re-downloads.
pub fn download(
    spec: &ModelSpec,
    dir: impl AsRef<Path>,
    progress: impl Fn(Asset, u64, Option<u64>),
) -> Result<(), DownloadError> {
    let dir = dir.as_ref();
    if is_ready(spec, dir) {
        return Ok(());
    }
    fs::create_dir_all(spec.dir(dir))?;
    fetch(&spec.gguf_url(), &spec.model_path(dir), |done, total| {
        progress(Asset::Model, done, total)
    })?;
    fetch(&spec.tokenizer_url(), &spec.tokenizer_path(dir), |done, total| {
        progress(Asset::Tokenizer, done, total)
    })?;
    Ok(())
}

/// Download the bundled 0.5B into `dir`. Legacy entry point retained for the
/// app's existing download flow; equivalent to [`download`] on
/// [`catalog::CLASSIFIER`].
pub fn download_all(
    dir: impl AsRef<Path>,
    progress: impl Fn(Asset, u64, Option<u64>),
) -> Result<(), DownloadError> {
    download(catalog::CLASSIFIER, dir, progress)
}

/// True when `spec`'s weights and tokenizer are both present under `dir`, i.e.
/// it can run without a download.
pub fn is_ready(spec: &ModelSpec, dir: impl AsRef<Path>) -> bool {
    resolve(spec, dir.as_ref()).is_some()
}

/// The models from the catalogue currently present under `dir`, in catalogue
/// order. Lets the app show what's installed without probing each spec.
pub fn downloaded_models(dir: impl AsRef<Path>) -> Vec<&'static ModelSpec> {
    let dir = dir.as_ref();
    catalog::CATALOG.iter().filter(|spec| is_ready(spec, dir)).collect()
}

/// Delete `spec`'s files under `dir` (both the per-model directory and, for the
/// bundled 0.5B, any legacy flat files), then drop the now-empty directory.
/// Missing files are not an error.
pub fn remove(spec: &ModelSpec, dir: impl AsRef<Path>) -> std::io::Result<()> {
    let dir = dir.as_ref();
    let mut targets = vec![spec.model_path(dir), spec.tokenizer_path(dir)];
    if let Some((model, tok)) = spec.legacy_flat_paths(dir) {
        targets.push(model);
        targets.push(tok);
    }
    for path in targets {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    // Best-effort: the per-model dir is only removable once empty, which is
    // exactly the state we want to leave behind.
    let _ = fs::remove_dir(spec.dir(dir));
    Ok(())
}

/// The existing `(weights, tokenizer)` paths for `spec` under `dir`, or `None`
/// if either is missing. Prefers the per-model layout and falls back to the
/// legacy flat layout for the bundled 0.5B — the migration path that keeps
/// pre-catalogue installs working without a re-download.
pub(crate) fn resolve(spec: &ModelSpec, dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let (model, tok) = (spec.model_path(dir), spec.tokenizer_path(dir));
    if model.is_file() && tok.is_file() {
        return Some((model, tok));
    }
    if let Some((model, tok)) = spec.legacy_flat_paths(dir)
        && model.is_file()
        && tok.is_file()
    {
        return Some((model, tok));
    }
    None
}

/// Stream `url` to `final_path`, resuming a prior `.part` and revealing the
/// finished file atomically. Skips work if `final_path` already exists.
fn fetch(
    url: &str,
    final_path: &Path,
    progress: impl Fn(u64, Option<u64>),
) -> Result<(), DownloadError> {
    if final_path.exists() {
        return Ok(());
    }
    if let Some(parent) = final_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let part_path = part_path(final_path);

    super::ensure_tls();
    let client = reqwest::blocking::Client::builder()
        .timeout(None) // large files; let the stream run
        .build()
        .map_err(|e| DownloadError::Network(e.to_string()))?;

    // Resume if a partial file is already on disk.
    let resume_from = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(url);
    if resume_from > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
    }

    let resp = req.send().map_err(|e| DownloadError::Network(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(DownloadError::Http(status.as_u16()));
    }

    // 206 → server honoured the range and we append; anything else (200) means a
    // full body, so start the part file over.
    let resuming = resume_from > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT;
    let start = if resuming { resume_from } else { 0 };
    let total = resp.content_length().map(|len| start + len);

    let mut file = if resuming {
        OpenOptions::new().append(true).open(&part_path)?
    } else {
        File::create(&part_path)?
    };

    let mut reader = resp;
    let mut buf = vec![0u8; CHUNK];
    let mut done = start;
    progress(done, total);
    loop {
        let n = reader.read(&mut buf).map_err(|e| DownloadError::Network(e.to_string()))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        progress(done, total);
    }
    file.sync_all()?;
    drop(file);

    // Atomic reveal: the finished bytes only appear under the real name once the
    // whole stream landed.
    fs::rename(&part_path, final_path)?;
    Ok(())
}

/// `final_path` with a `.part` suffix appended to the file name — kept as an
/// `OsString` push so no assumption is made about UTF-8 in the path.
fn part_path(final_path: &Path) -> PathBuf {
    let mut name: OsString = final_path.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::catalog::{QWEN2_5_0_5B_INSTRUCT, QWEN2_5_CODER_3B_INSTRUCT};

    /// A scratch dir unique to each test, cleaned on drop.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "tentakit-dl-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        File::create(path).unwrap();
    }

    #[test]
    fn part_path_appends_suffix() {
        assert_eq!(part_path(Path::new("/m/model.gguf")), Path::new("/m/model.gguf.part"));
    }

    #[test]
    fn not_ready_when_missing() {
        let d = TempDir::new("missing");
        assert!(!is_ready(&QWEN2_5_CODER_3B_INSTRUCT, d.path()));
        assert!(downloaded_models(d.path()).is_empty());
    }

    #[test]
    fn ready_in_per_model_layout() {
        let d = TempDir::new("permodel");
        let spec = &QWEN2_5_CODER_3B_INSTRUCT;
        touch(&spec.model_path(d.path()));
        touch(&spec.tokenizer_path(d.path()));
        assert!(is_ready(spec, d.path()));
        let (model, tok) = resolve(spec, d.path()).unwrap();
        assert_eq!(model, spec.model_path(d.path()));
        assert_eq!(tok, spec.tokenizer_path(d.path()));
        assert_eq!(downloaded_models(d.path()).iter().map(|s| s.id).collect::<Vec<_>>(), vec![spec.id]);
    }

    #[test]
    fn legacy_flat_0_5b_is_found_without_re_download() {
        // Simulate a pre-catalogue install: 0.5B files flat in the models dir.
        let d = TempDir::new("legacy");
        let spec = &QWEN2_5_0_5B_INSTRUCT;
        let (flat_model, flat_tok) = spec.legacy_flat_paths(d.path()).unwrap();
        touch(&flat_model);
        touch(&flat_tok);

        // The per-model layout is absent, yet the model resolves (to the flat
        // files) and reports ready — so nothing would be re-downloaded.
        assert!(!spec.model_path(d.path()).exists());
        assert!(is_ready(spec, d.path()));
        let (model, tok) = resolve(spec, d.path()).unwrap();
        assert_eq!(model, flat_model);
        assert_eq!(tok, flat_tok);
    }

    #[test]
    fn per_model_layout_wins_over_legacy_flat() {
        let d = TempDir::new("bothlayouts");
        let spec = &QWEN2_5_0_5B_INSTRUCT;
        let (flat_model, flat_tok) = spec.legacy_flat_paths(d.path()).unwrap();
        touch(&flat_model);
        touch(&flat_tok);
        touch(&spec.model_path(d.path()));
        touch(&spec.tokenizer_path(d.path()));
        let (model, _) = resolve(spec, d.path()).unwrap();
        assert_eq!(model, spec.model_path(d.path()), "per-model layout should be preferred");
    }

    #[test]
    fn remove_clears_both_layouts_and_dir() {
        let d = TempDir::new("remove");
        let spec = &QWEN2_5_0_5B_INSTRUCT;
        let (flat_model, flat_tok) = spec.legacy_flat_paths(d.path()).unwrap();
        touch(&flat_model);
        touch(&flat_tok);
        touch(&spec.model_path(d.path()));
        touch(&spec.tokenizer_path(d.path()));

        remove(spec, d.path()).unwrap();
        assert!(!is_ready(spec, d.path()));
        assert!(!flat_model.exists() && !flat_tok.exists());
        assert!(!spec.dir(d.path()).exists(), "empty per-model dir should be removed");
        // Removing again is a no-op, not an error.
        remove(spec, d.path()).unwrap();
    }

    #[test]
    fn asset_filenames_point_at_classifier_paths() {
        // The legacy Asset surface must resolve to the classifier's canonical
        // per-model files when joined onto the models dir.
        let base = Path::new("/models");
        assert_eq!(
            base.join(Asset::Model.filename()),
            catalog::CLASSIFIER.model_path(base)
        );
        assert_eq!(
            base.join(Asset::Tokenizer.filename()),
            catalog::CLASSIFIER.tokenizer_path(base)
        );
    }
}
