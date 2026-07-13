//! The command-line face of Tentakit. Every subcommand drives the same core
//! engine the UI uses. No subcommand (or `ui`) hands off to the graphical app.

use std::io::{IsTerminal, Read};

use clap::{Parser, Subcommand};
use tentakit_core::{Input, Params, Registry};

#[derive(Parser)]
#[command(name = "tentakit", version, about = "A fast, keyboard-first developer toolkit")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// List all available tools
    List,
    /// Run a tool by id; input comes from the argument or piped stdin
    Run {
        /// Tool id, e.g. "jwt.decode"
        id: String,
        /// Literal input; if omitted, Tentakit reads stdin
        input: Option<String>,
        /// Parameter as key=value (repeatable), e.g. -p mode=decode
        #[arg(short, long = "param", value_parser = parse_kv)]
        params: Vec<(String, String)>,
    },
    /// Ask the configured AI provider about piped text
    Ask {
        /// The question or instruction
        prompt: Vec<String>,
        /// Override the model — a catalogue id for the built-in provider, or the
        /// server's model name for a remote one
        #[arg(long)]
        model: Option<String>,
    },
    /// Launch the graphical UI
    Ui,
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("expected key=value, got '{s}'"))
}

/// What `main` should do after the CLI has parsed (and possibly handled) args.
pub enum Action {
    LaunchUi,
    Done,
}

pub fn run() -> anyhow::Result<Action> {
    let cli = Cli::parse();
    match cli.command {
        None | Some(Command::Ui) => Ok(Action::LaunchUi),
        Some(Command::List) => {
            list();
            Ok(Action::Done)
        }
        Some(Command::Run { id, input, params }) => {
            run_tool(&id, input, params)?;
            Ok(Action::Done)
        }
        Some(Command::Ask { prompt, model }) => {
            ask(prompt.join(" "), model)?;
            Ok(Action::Done)
        }
    }
}

/// Print a line to stdout, exiting quietly if the reader closed the pipe
/// early (e.g. `tentakit list | head`) — Rust ignores SIGPIPE, so the closed
/// pipe surfaces as a write error that `println!` would turn into a panic.
fn emit(line: impl std::fmt::Display) {
    use std::io::Write;
    if writeln!(std::io::stdout(), "{line}").is_err() {
        std::process::exit(0);
    }
}

fn read_stdin() -> String {
    let mut buf = String::new();
    if !std::io::stdin().is_terminal() {
        let _ = std::io::stdin().read_to_string(&mut buf);
    }
    buf.trim_end_matches('\n').to_string()
}

fn list() {
    let registry = Registry::with_builtins();
    let mut tools: Vec<_> = registry.all().iter().collect();
    tools.sort_by_key(|t| (t.category().label(), t.name()));

    let mut last = "";
    for tool in tools {
        let category = tool.category().label();
        if category != last {
            emit(format_args!("\n{category}"));
            last = category;
        }
        emit(format_args!("  {:<16} {}", tool.id(), tool.name()));
    }
}

fn run_tool(id: &str, input: Option<String>, params: Vec<(String, String)>) -> anyhow::Result<()> {
    let registry = Registry::with_builtins();
    let tool = registry
        .get(id)
        .ok_or_else(|| anyhow::anyhow!("unknown tool '{id}'. Try `tentakit list`."))?;

    let raw = input.unwrap_or_else(read_stdin);
    let input = if raw.is_empty() { Input::Empty } else { Input::Text(raw) };

    let mut resolved = Params::new();
    for (k, v) in params {
        resolved.set(k, v);
    }
    let resolved = resolved.with_defaults(&tool.params());

    let output = tool.run(&input, &resolved)?;
    emit(output.body);
    Ok(())
}

fn ask(prompt: String, model_override: Option<String>) -> anyhow::Result<()> {
    use tentakit_core::ai::{AgentEvent, Builtin, ModelSpec, ProviderConfig, Role};

    use crate::config::{self, AiProvider, Config};

    let config = Config::load();
    let input = read_stdin();

    // `agentic` mirrors the UI's gating: endpoints always tool-call; the
    // built-in only when the selected ask model is a Coder (`Role::Ask`) model.
    let (provider, agentic) = match config.ai.provider {
        AiProvider::Off => anyhow::bail!(
            "AI is off. Turn it on in Settings (⌘,) → AI, or set `provider` under \
             `[ai]` in config.toml to \"builtin\", \"openai\", or \"anthropic\"."
        ),
        AiProvider::Builtin => {
            let dir = config::data_dir()
                .map(|d| d.join("models"))
                .ok_or_else(|| anyhow::anyhow!("could not resolve the data directory"))?;
            if !Builtin::is_ready(&dir) {
                anyhow::bail!(
                    "the built-in model isn't downloaded. Open Settings (⌘,) → AI → \
                     Built-in and download it, then try again."
                );
            }
            // The selected ask model, or a --model override; an unknown or
            // not-downloaded id degrades to the 0.5B inside the runner.
            let ask_model_id = model_override
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| config.ai.builtin_ask_model.clone());
            let agentic = ModelSpec::by_id(&ask_model_id).role == Role::Ask;
            (ProviderConfig::BuiltinAsk { models_dir: dir, ask_model_id }.build(), agentic)
        }
        AiProvider::OpenAi => {
            let model = model_override
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .or_else(|| {
                    let m = config.ai.openai_model.trim();
                    (!m.is_empty()).then(|| m.to_string())
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no OpenAI model set. Pass --model, or set `openai_model` under \
                         `[ai]` in config.toml."
                    )
                })?;
            let api_key = {
                let k = config.ai.openai_api_key.trim();
                (!k.is_empty()).then(|| k.to_string())
            };
            let cfg = ProviderConfig::Remote {
                base_url: config.ai.openai_endpoint.clone(),
                model,
                api_key,
            };
            (cfg.build(), true)
        }
        AiProvider::Anthropic => {
            let model = model_override
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| config.ai.anthropic_model.clone());
            let cfg = ProviderConfig::Anthropic {
                base_url: config.ai.anthropic_endpoint.clone(),
                model,
                api_key: config.ai.anthropic_api_key.clone(),
            };
            (cfg.build(), true)
        }
    };

    // Enrich the ask with guidance and grounding facts (the current time, and —
    // on the plain path — pre-computed tool output and the tool list) so the
    // model answers from ground truth rather than guessing. The question rides
    // separately from that context.
    let registry = Registry::with_builtins();
    let mode =
        if agentic { tentakit_core::ai::AskMode::Agentic } else { tentakit_core::ai::AskMode::Plain };
    let request = tentakit_core::ai::build_ask(&input, &registry, tentakit_core::ai::now(), mode);
    let answer = if agentic {
        // Agentic run: the web tools only — the CLI has no buffer to edit, so
        // the editor actions are withheld and any staged edit is impossible.
        let mut tools = crate::agent::tool_defs(&registry);
        tools.retain(|t| !t.name.starts_with("editor."));
        let mut staged = Vec::new();
        let mut exec = |call: &tentakit_core::ai::ToolCall| {
            crate::agent::exec_tool_call(&registry, &input, &config.ai, call, &mut staged)
        };
        // Narrate tool use on stderr so a piped stdout stays clean.
        let mut events = |event: AgentEvent| {
            if let AgentEvent::ToolCall { name, args } = event {
                eprintln!("· {name} {args}");
            }
        };
        provider.ask_agentic(
            &request.system,
            &prompt,
            &request.context,
            &tools,
            &mut exec,
            &mut events,
            config.ai.agent_max_steps,
        )?
    } else {
        provider.ask_with(&request.system, &prompt, &request.context)?
    };
    emit(answer);
    Ok(())
}
