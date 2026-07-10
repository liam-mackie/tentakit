//! Fetches the built-in model and tokenizer into a caller-provided directory.
//! Blocking and streaming, with a progress callback the UI can throttle. Writes
//! to a `.part` file and renames on success so a half-finished download never
//! looks complete; resumes a `.part` via an HTTP Range request when possible.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// One downloadable asset. Filenames are what `builtin` expects to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asset {
    Model,
    Tokenizer,
}

impl Asset {
    pub fn filename(self) -> &'static str {
        match self {
            Asset::Model => "qwen2.5-0.5b-instruct-q4_k_m.gguf",
            Asset::Tokenizer => "tokenizer.json",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Asset::Model => "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf",
            Asset::Tokenizer => "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct/resolve/main/tokenizer.json",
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

/// Download both assets into `dir`. `progress` is called as bytes arrive with
/// `(asset, bytes_done, total_bytes)`; `total` is `None` if the server withheld
/// a length. Assets already present are skipped.
pub fn download_all(
    dir: impl AsRef<Path>,
    progress: impl Fn(Asset, u64, Option<u64>),
) -> Result<(), DownloadError> {
    let dir = dir.as_ref();
    for asset in [Asset::Model, Asset::Tokenizer] {
        download(asset, dir, |done, total| progress(asset, done, total))?;
    }
    Ok(())
}

/// Download a single `asset` into `dir`, returning the final path. Skips work if
/// the finished file already exists. Resumes a prior `.part` via a Range request.
pub fn download(
    asset: Asset,
    dir: impl AsRef<Path>,
    progress: impl Fn(u64, Option<u64>),
) -> Result<PathBuf, DownloadError> {
    let dir = dir.as_ref();
    fs::create_dir_all(dir)?;

    let final_path = dir.join(asset.filename());
    if final_path.exists() {
        return Ok(final_path);
    }
    let part_path = dir.join(format!("{}.part", asset.filename()));

    super::ensure_tls();
    let client = reqwest::blocking::Client::builder()
        .timeout(None) // large files; let the stream run
        .build()
        .map_err(|e| DownloadError::Network(e.to_string()))?;

    // Resume if a partial file is already on disk.
    let resume_from = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(asset.url());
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

    // Atomic reveal: the finished bytes only appear under the real name once
    // the whole stream landed.
    fs::rename(&part_path, &final_path)?;
    Ok(final_path)
}
