//! Persistent settings, stored as TOML in the platform config dir.
//!
//! Everything degrades to defaults: a missing file, missing fields, or a
//! corrupt file all resolve to sensible values without ever failing to boot.
//! `TENTAKIT_CONFIG_DIR` / `TENTAKIT_DATA_DIR` redirect the config and data
//! roots — used by tests and to keep the real user dirs untouched during dev.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::keys::KeysConfig;
use crate::theme::Mode;

/// How the theme is chosen: follow the OS, or pin one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemePref {
    /// The status-bar toggle steps through the three prefs in this order.
    pub fn cycle(self) -> ThemePref {
        match self {
            ThemePref::Dark => ThemePref::Light,
            ThemePref::Light => ThemePref::System,
            ThemePref::System => ThemePref::Dark,
        }
    }
}

/// Which AI backend answers suggestions and `ask`. `Off` is the default and the
/// only state in which nothing ever loads or reaches the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiProvider {
    #[default]
    Off,
    Builtin,
    Remote,
}

/// AI settings. `provider` gates everything; the `remote_*` fields configure the
/// OpenAI-compatible backend and are inert while another provider is selected.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default)]
    pub provider: AiProvider,
    /// Which catalogue model answers `ask` under the built-in provider. A
    /// catalogue id (see `ModelSpec::by_id`); an unknown or not-downloaded id
    /// degrades to the default at run time. Classification always uses the 0.5B.
    #[serde(default = "default_builtin_ask_model")]
    pub builtin_ask_model: String,
    #[serde(default = "default_remote_endpoint")]
    pub remote_endpoint: String,
    #[serde(default)]
    pub remote_model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remote_api_key: String,

    // Ollama-era keys, read once for migration and never written back. An old
    // config predates the provider picker, so its endpoint/model fold into the
    // remote settings while the provider stays Off — AI still never auto-runs.
    #[serde(default, skip_serializing)]
    endpoint: Option<String>,
    #[serde(default, skip_serializing)]
    model: Option<String>,
}

fn default_remote_endpoint() -> String {
    "http://localhost:11434/v1".to_string()
}

fn default_builtin_ask_model() -> String {
    tentakit_core::ai::catalog::DEFAULT_ASK.id.to_string()
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: AiProvider::Off,
            builtin_ask_model: default_builtin_ask_model(),
            remote_endpoint: default_remote_endpoint(),
            remote_model: String::new(),
            remote_api_key: String::new(),
            endpoint: None,
            model: None,
        }
    }
}

impl AiConfig {
    /// Fold any legacy `endpoint`/`model` keys into the remote settings. Only old
    /// files carry them (new writes never emit the keys), so their presence is a
    /// reliable "migrate me" signal.
    fn migrate_legacy(&mut self) {
        if let Some(endpoint) = self.endpoint.take() {
            self.remote_endpoint = endpoint;
        }
        if let Some(model) = self.model.take() {
            self.remote_model = model;
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub theme: ThemePref,
    #[serde(default)]
    pub ai: AiConfig,
    #[serde(default, skip_serializing_if = "KeysConfig::is_empty")]
    pub keys: KeysConfig,
}

impl Config {
    /// Reads the config, falling back to defaults for anything missing or
    /// malformed. A corrupt file earns one stderr line and is otherwise ignored.
    pub fn load() -> Config {
        let Some(path) = config_path() else {
            return Config::default();
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Config::default(),
            Err(e) => {
                eprintln!("tentakit: could not read config ({e}); using defaults");
                return Config::default();
            }
        };
        match toml::from_str::<Config>(&text) {
            Ok(mut config) => {
                config.ai.migrate_legacy();
                config
            }
            Err(e) => {
                eprintln!("tentakit: config is invalid ({e}); using defaults");
                Config::default()
            }
        }
    }

    /// Writes the config atomically. Failures are reported, never fatal.
    pub fn save(&self) {
        let Some(path) = config_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let text = match toml::to_string_pretty(self) {
            Ok(text) => text,
            Err(e) => {
                eprintln!("tentakit: could not encode config ({e})");
                return;
            }
        };
        if let Err(e) = atomic_write(&path, text.as_bytes()) {
            eprintln!("tentakit: could not write config ({e})");
        }
    }
}

/// Resolves a theme preference to a concrete rendering mode. `System` reads the
/// OS preference; an unknown OS answer falls back to dark (the primary theme).
pub fn resolve_mode(pref: ThemePref) -> Mode {
    match pref {
        ThemePref::Dark => Mode::Dark,
        ThemePref::Light => Mode::Light,
        ThemePref::System => match dark_light::detect() {
            Ok(dark_light::Mode::Light) => Mode::Light,
            _ => Mode::Dark,
        },
    }
}

// --- paths --------------------------------------------------------------

fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("com", "octopus", "tentakit")
}

/// The config directory: `TENTAKIT_CONFIG_DIR` if set, else the platform default.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("TENTAKIT_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    project_dirs().map(|d| d.config_dir().to_path_buf())
}

/// The data directory: `TENTAKIT_DATA_DIR` if set, else the platform default.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("TENTAKIT_DATA_DIR") {
        return Some(PathBuf::from(dir));
    }
    project_dirs().map(|d| d.data_dir().to_path_buf())
}

/// The full path to the config file, if a config dir is resolvable.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.toml"))
}

/// Writes bytes to `path` atomically: fill a temp sibling, then rename over.
/// A rename is atomic on the same filesystem, so a reader never sees a
/// half-written file even if the process dies mid-write.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Points the config dir at a scratch path for the duration of a closure.
    /// Serialised via a mutex because env vars are process-global.
    fn with_config_dir<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
        use std::sync::Mutex;
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().unwrap();
        // SAFETY: guarded by LOCK so no other test mutates the environment concurrently.
        unsafe { std::env::set_var("TENTAKIT_CONFIG_DIR", dir) };
        let out = f();
        unsafe { std::env::remove_var("TENTAKIT_CONFIG_DIR") };
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tentakit-cfg-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = scratch("round-trip");
        with_config_dir(&dir, || {
            let config = Config {
                theme: ThemePref::Light,
                ai: AiConfig {
                    provider: AiProvider::Remote,
                    builtin_ask_model: "qwen2.5-coder-3b-instruct".into(),
                    remote_endpoint: "http://box:9999/v1".into(),
                    remote_model: "mistral".into(),
                    remote_api_key: "sk-secret".into(),
                    ..AiConfig::default()
                },
                ..Config::default()
            };
            config.save();

            let read = Config::load();
            assert_eq!(read.theme, ThemePref::Light);
            assert_eq!(read.ai.provider, AiProvider::Remote);
            assert_eq!(read.ai.builtin_ask_model, "qwen2.5-coder-3b-instruct");
            assert_eq!(read.ai.remote_endpoint, "http://box:9999/v1");
            assert_eq!(read.ai.remote_model, "mistral");
            assert_eq!(read.ai.remote_api_key, "sk-secret");
        });
    }

    #[test]
    fn builtin_ask_model_defaults_to_the_bundled_model() {
        // Absent from an on-disk config, it resolves to the catalogue default
        // (the 0.5B) rather than an empty string, so `ask` always has a model.
        let dir = scratch("ask-model-default");
        with_config_dir(&dir, || {
            fs::write(dir.join("config.toml"), b"theme = \"dark\"\n[ai]\nprovider = \"builtin\"\n")
                .unwrap();
            let config = Config::load();
            assert_eq!(config.ai.builtin_ask_model, "qwen2.5-0.5b-instruct");
        });
    }

    #[test]
    fn unknown_keys_are_ignored() {
        // Window position used to be persisted, so existing configs may still
        // carry a [window] block. Unknown sections and keys must load into the
        // current schema without erroring, falling back to defaults.
        let dir = scratch("unknown");
        with_config_dir(&dir, || {
            fs::write(
                dir.join("config.toml"),
                b"theme = \"light\"\nfuture_flag = 42\n[window]\nx = 120.5\ny = 64.0\n",
            )
            .unwrap();
            let config = Config::load();
            assert_eq!(config.theme, ThemePref::Light);
            assert_eq!(config.ai.provider, AiProvider::Off);
        });
    }

    #[test]
    fn missing_file_is_defaults() {
        let dir = scratch("missing");
        with_config_dir(&dir, || {
            let config = Config::load();
            assert_eq!(config.theme, ThemePref::System);
            assert_eq!(config.ai.provider, AiProvider::Off);
            assert_eq!(config.ai.remote_endpoint, "http://localhost:11434/v1");
            assert!(config.ai.remote_model.is_empty());
        });
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults() {
        let dir = scratch("corrupt");
        with_config_dir(&dir, || {
            fs::write(dir.join("config.toml"), b"this is not valid = = toml [[[").unwrap();
            let config = Config::load();
            assert_eq!(config.theme, ThemePref::System);
            assert_eq!(config.ai.provider, AiProvider::Off);
        });
    }

    #[test]
    fn partial_file_keeps_defaults_for_missing_fields() {
        let dir = scratch("partial");
        with_config_dir(&dir, || {
            fs::write(dir.join("config.toml"), b"theme = \"dark\"\n").unwrap();
            let config = Config::load();
            assert_eq!(config.theme, ThemePref::Dark);
            // [ai] absent entirely -> provider off, remote fields fall back.
            assert_eq!(config.ai.provider, AiProvider::Off);
            assert_eq!(config.ai.remote_endpoint, "http://localhost:11434/v1");
        });
    }

    #[test]
    fn legacy_ollama_keys_migrate_to_remote_settings() {
        let dir = scratch("legacy");
        with_config_dir(&dir, || {
            // A pre-picker config with only the old [ai] endpoint/model keys.
            fs::write(
                dir.join("config.toml"),
                b"theme = \"dark\"\n[ai]\nendpoint = \"http://box:11434\"\nmodel = \"llama3.2\"\n",
            )
            .unwrap();
            let config = Config::load();
            // Provider stays off (the user must opt in), but the old values are
            // preserved as the remote settings rather than lost or erroring.
            assert_eq!(config.ai.provider, AiProvider::Off);
            assert_eq!(config.ai.remote_endpoint, "http://box:11434");
            assert_eq!(config.ai.remote_model, "llama3.2");
        });
    }

    #[test]
    fn cycle_walks_dark_light_system() {
        assert_eq!(ThemePref::Dark.cycle(), ThemePref::Light);
        assert_eq!(ThemePref::Light.cycle(), ThemePref::System);
        assert_eq!(ThemePref::System.cycle(), ThemePref::Dark);
    }
}
