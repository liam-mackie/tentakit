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
    /// Any OpenAI-compatible chat endpoint — hosted OpenAI or a local server
    /// (LM Studio, oMLX, vLLM, …).
    OpenAi,
    /// The Anthropic Messages API.
    Anthropic,
}

/// How an agentic edit to the buffer lands: proposed for the user to apply, or
/// applied straight away (each still wrapped in an undo step).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApplyMode {
    /// Show an Apply/Discard affordance; the buffer changes only on Apply.
    #[default]
    Propose,
    /// Apply the edit immediately (still undoable).
    Auto,
}

/// Which backend answers `web.search`. The keyless default scrapes DuckDuckGo's
/// lite endpoint; the others are JSON APIs that need a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebBackend {
    #[default]
    DuckDuckGo,
    Brave,
    Tavily,
}

/// AI settings. `provider` gates everything; the `openai_*` / `anthropic_*`
/// fields configure their endpoints and are inert while another provider is
/// selected. The agentic `ask` loop is on whenever the provider can tool-call;
/// the `agent_*` / `web_*` fields tune how it behaves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default)]
    pub provider: AiProvider,
    /// Which catalogue model answers `ask` under the built-in provider. A
    /// catalogue id (see `ModelSpec::by_id`); an unknown or not-downloaded id
    /// degrades to the default at run time.
    #[serde(default = "default_builtin_ask_model")]
    pub builtin_ask_model: String,
    #[serde(default = "default_openai_endpoint")]
    pub openai_endpoint: String,
    #[serde(default)]
    pub openai_model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openai_api_key: String,
    #[serde(default = "default_anthropic_endpoint")]
    pub anthropic_endpoint: String,
    #[serde(default = "default_anthropic_model")]
    pub anthropic_model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub anthropic_api_key: String,

    #[serde(default)]
    pub agent_apply_mode: ApplyMode,
    #[serde(default)]
    pub web_search_backend: WebBackend,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub web_search_api_key: String,
    /// How many tool-call round-trips the loop may take before it must answer.
    #[serde(default = "default_agent_max_steps")]
    pub agent_max_steps: usize,
    /// Whether the ask panel shows the agent's thinking and tool calls.
    #[serde(default = "default_true")]
    pub show_agent_trace: bool,
}

fn default_openai_endpoint() -> String {
    "http://localhost:11434/v1".to_string()
}

fn default_anthropic_endpoint() -> String {
    "https://api.anthropic.com".to_string()
}

fn default_anthropic_model() -> String {
    "claude-opus-4-8".to_string()
}

fn default_builtin_ask_model() -> String {
    tentakit_core::ai::catalog::DEFAULT_ASK.id.to_string()
}

fn default_agent_max_steps() -> usize {
    6
}

fn default_true() -> bool {
    true
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: AiProvider::Off,
            builtin_ask_model: default_builtin_ask_model(),
            openai_endpoint: default_openai_endpoint(),
            openai_model: String::new(),
            openai_api_key: String::new(),
            anthropic_endpoint: default_anthropic_endpoint(),
            anthropic_model: default_anthropic_model(),
            anthropic_api_key: String::new(),
            agent_apply_mode: ApplyMode::Propose,
            web_search_backend: WebBackend::DuckDuckGo,
            web_search_api_key: String::new(),
            agent_max_steps: default_agent_max_steps(),
            show_agent_trace: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub theme: ThemePref,
    /// The output panel's share of the editor body, set by dragging the
    /// divider. `None` means the default split; the app clamps on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_share: Option<f32>,
    /// The window's last size `(width, height)`, so a summon reopens at the size
    /// the user left it. `None` before the first resize (a fresh install opens
    /// at the default). Position stays session-only by design; only size sticks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_size: Option<(f32, f32)>,
    /// The regex replace preview's diff style: `false` (default) is the stacked
    /// unified diff, `true` the side-by-side (left→right) view. Toggled in the
    /// preview's header and remembered.
    #[serde(default)]
    pub diff_split: bool,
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
            Ok(config) => config,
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
                    provider: AiProvider::OpenAi,
                    builtin_ask_model: "qwen2.5-coder-3b-instruct".into(),
                    openai_endpoint: "http://box:9999/v1".into(),
                    openai_model: "mistral".into(),
                    openai_api_key: "sk-secret".into(),
                    anthropic_model: "claude-opus-4-8".into(),
                    anthropic_api_key: "sk-ant-secret".into(),
                    ..AiConfig::default()
                },
                ..Config::default()
            };
            config.save();

            let read = Config::load();
            assert_eq!(read.theme, ThemePref::Light);
            assert_eq!(read.ai.provider, AiProvider::OpenAi);
            assert_eq!(read.ai.builtin_ask_model, "qwen2.5-coder-3b-instruct");
            assert_eq!(read.ai.openai_endpoint, "http://box:9999/v1");
            assert_eq!(read.ai.openai_model, "mistral");
            assert_eq!(read.ai.openai_api_key, "sk-secret");
            assert_eq!(read.ai.anthropic_model, "claude-opus-4-8");
            assert_eq!(read.ai.anthropic_api_key, "sk-ant-secret");
        });
    }

    #[test]
    fn anthropic_provider_round_trips() {
        let dir = scratch("anthropic-round-trip");
        with_config_dir(&dir, || {
            let config = Config {
                ai: AiConfig { provider: AiProvider::Anthropic, ..AiConfig::default() },
                ..Config::default()
            };
            config.save();
            let read = Config::load();
            assert_eq!(read.ai.provider, AiProvider::Anthropic);
            assert_eq!(read.ai.anthropic_endpoint, "https://api.anthropic.com");
            assert_eq!(read.ai.anthropic_model, "claude-opus-4-8");
        });
    }

    #[test]
    fn builtin_ask_model_defaults_to_the_bundled_model() {
        // Absent from an on-disk config, it resolves to the catalogue default
        // rather than an empty string, so `ask` always has a model.
        let dir = scratch("ask-model-default");
        with_config_dir(&dir, || {
            fs::write(dir.join("config.toml"), b"theme = \"dark\"\n[ai]\nprovider = \"builtin\"\n")
                .unwrap();
            let config = Config::load();
            assert_eq!(config.ai.builtin_ask_model, tentakit_core::ai::catalog::DEFAULT_ASK.id);
        });
    }

    #[test]
    fn agent_settings_round_trip() {
        let dir = scratch("agent-round-trip");
        with_config_dir(&dir, || {
            let config = Config {
                ai: AiConfig {
                    provider: AiProvider::OpenAi,
                    openai_model: "m".into(),
                    agent_apply_mode: ApplyMode::Auto,
                    web_search_backend: WebBackend::Brave,
                    web_search_api_key: "brave-key".into(),
                    agent_max_steps: 9,
                    show_agent_trace: false,
                    ..AiConfig::default()
                },
                ..Config::default()
            };
            config.save();

            let read = Config::load();
            assert_eq!(read.ai.agent_apply_mode, ApplyMode::Auto);
            assert_eq!(read.ai.web_search_backend, WebBackend::Brave);
            assert_eq!(read.ai.web_search_api_key, "brave-key");
            assert_eq!(read.ai.agent_max_steps, 9);
            assert!(!read.ai.show_agent_trace);
        });
    }

    #[test]
    fn agent_settings_default_when_absent() {
        // A config with only the provider set leaves every agent field at its
        // default, resolving without migration.
        let dir = scratch("agent-default");
        with_config_dir(&dir, || {
            fs::write(dir.join("config.toml"), b"[ai]\nprovider = \"openai\"\n").unwrap();
            let config = Config::load();
            assert_eq!(config.ai.provider, AiProvider::OpenAi);
            assert_eq!(config.ai.agent_apply_mode, ApplyMode::Propose);
            assert_eq!(config.ai.web_search_backend, WebBackend::DuckDuckGo);
            assert_eq!(config.ai.agent_max_steps, 6);
            assert!(config.ai.show_agent_trace);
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
            assert_eq!(config.ai.openai_endpoint, "http://localhost:11434/v1");
            assert!(config.ai.openai_model.is_empty());
            assert_eq!(config.ai.anthropic_endpoint, "https://api.anthropic.com");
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
            // [ai] absent entirely -> provider off, endpoint fields fall back.
            assert_eq!(config.ai.provider, AiProvider::Off);
            assert_eq!(config.ai.openai_endpoint, "http://localhost:11434/v1");
        });
    }

    #[test]
    fn cycle_walks_dark_light_system() {
        assert_eq!(ThemePref::Dark.cycle(), ThemePref::Light);
        assert_eq!(ThemePref::Light.cycle(), ThemePref::System);
        assert_eq!(ThemePref::System.cycle(), ThemePref::Dark);
    }
}
