//! A fully local model runner: loads the Qwen2.5-0.5B-Instruct GGUF with candle
//! and answers/classifies with no network. Nothing loads until the first call,
//! and nothing runs unless the user picked this provider and downloaded the
//! files. Metal on macOS, CPU everywhere else.

use super::{download::Asset, AiError, Provider, Suggestion};
use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor, D};
use candle_transformers::models::quantized_qwen2::ModelWeights;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokenizers::Tokenizer;

/// The free-form `ask` path allows a longer (still bounded) reply.
const MAX_ASK_TOKENS: usize = 200;

/// Classification uses constrained scoring, not free generation: we score each
/// tool (plus an explicit "none") as a candidate answer and pick the argmax.
/// The "no tool fits" candidate. Phrased to compete for raw data/code (which are
/// not tool requests) without pulling genuine requests toward it — a plain "None
/// of these" lets the weak model force pasted data into some tool.
const NONE_LABEL: &str = "None — this is just data or code, not a request";
/// A pick below this softmax probability, or within this margin of the runner-
/// up, is treated as "not sure" and dropped — the guard against confident junk.
const MIN_CONFIDENCE: f32 = 0.30;
const MIN_MARGIN: f32 = 0.06;

/// System turn for the chat template. The task-specific instruction rides in
/// the user turn (e.g. the router prompt).
const SYSTEM: &str = "You are a concise assistant embedded in a developer toolkit.";

/// A local model provider. Construction is cheap — the ~400MB model only loads
/// on the first `ask`/`classify`, then stays resident behind the mutex.
pub struct Builtin {
    models_dir: PathBuf,
    engine: Mutex<Option<Engine>>,
}

struct Engine {
    model: ModelWeights,
    tokenizer: Tokenizer,
    device: Device,
    device_label: &'static str,
    /// Token ids that end generation (`<|im_end|>`, `<|endoftext|>`).
    eos: Vec<u32>,
}

impl Builtin {
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self { models_dir: models_dir.into(), engine: Mutex::new(None) }
    }

    /// True when both the model and tokenizer are present in `models_dir`, i.e.
    /// the built-in provider can run without a download.
    pub fn is_ready(models_dir: impl AsRef<Path>) -> bool {
        let dir = models_dir.as_ref();
        dir.join(Asset::Model.filename()).is_file()
            && dir.join(Asset::Tokenizer.filename()).is_file()
    }

    /// Which device the loaded model is on ("Metal"/"CUDA"/"CPU"), or `None` if
    /// nothing has been loaded yet.
    pub fn device_label(&self) -> Option<&'static str> {
        lock(&self.engine).as_ref().map(|e| e.device_label)
    }

    /// Combine prompt + input the way Ollama does and generate under the default
    /// system turn.
    fn run(&self, prompt: &str, input: &str, max_new: usize) -> Result<String, AiError> {
        let user = if input.trim().is_empty() {
            prompt.to_string()
        } else {
            format!("{prompt}\n\n---\n{input}")
        };
        self.run_templated(SYSTEM, &user, max_new)
    }

    /// Wrap an explicit system turn and user turn in the Qwen chat template,
    /// load lazily, and generate. The template carries `system` as a real
    /// system message, so an enriched ask keeps its guidance separate from the
    /// content it reasons over.
    fn run_templated(&self, system: &str, user: &str, max_new: usize) -> Result<String, AiError> {
        let templated = chat_prompt(system, user);

        let mut guard = lock(&self.engine);
        if guard.is_none() {
            *guard = Some(Engine::load(&self.models_dir)?);
        }
        let engine = guard.as_mut().expect("just loaded");
        engine.generate(&templated, max_new)
    }
}

impl Provider for Builtin {
    fn ask(&self, prompt: &str, input: &str) -> Result<String, AiError> {
        self.run(prompt, input, MAX_ASK_TOKENS)
    }

    fn ask_with(&self, system: &str, question: &str, context: &str) -> Result<String, AiError> {
        // An empty system falls back to the default identity so the template
        // always has a system turn.
        let system = if system.trim().is_empty() { SYSTEM } else { system };
        let user = super::ask_user_turn(context, question);
        self.run_templated(system, &user, MAX_ASK_TOKENS)
    }

    fn classify(
        &self,
        input: &str,
        tools: &[(&str, &str, &str)],
    ) -> Result<Vec<Suggestion>, AiError> {
        if tools.is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = lock(&self.engine);
        if guard.is_none() {
            *guard = Some(Engine::load(&self.models_dir)?);
        }
        let engine = guard.as_mut().expect("just loaded");
        engine.classify_scored(input, tools)
    }
}

impl Engine {
    fn load(dir: &Path) -> Result<Engine, AiError> {
        let model_path = dir.join(Asset::Model.filename());
        let tok_path = dir.join(Asset::Tokenizer.filename());
        if !model_path.is_file() || !tok_path.is_file() {
            return Err(AiError::ModelMissing);
        }

        // Metal on macOS; CPU everywhere else (or if Metal init fails).
        let device = Device::new_metal(0).unwrap_or(Device::Cpu);
        let device_label = if device.is_metal() {
            "Metal"
        } else if device.is_cuda() {
            "CUDA"
        } else {
            "CPU"
        };

        let mut file = File::open(&model_path).map_err(|e| AiError::Load(e.to_string()))?;
        let content =
            gguf_file::Content::read(&mut file).map_err(|e| AiError::Load(e.to_string()))?;
        let model = ModelWeights::from_gguf(content, &mut file, &device)
            .map_err(|e| AiError::Load(e.to_string()))?;
        let tokenizer =
            Tokenizer::from_file(&tok_path).map_err(|e| AiError::Load(e.to_string()))?;

        let eos = ["<|im_end|>", "<|endoftext|>"]
            .iter()
            .filter_map(|t| tokenizer.token_to_id(t))
            .collect();

        Ok(Engine { model, tokenizer, device, device_label, eos })
    }

    /// Greedy (temperature-0) decode of at most `max_new` tokens from a fully
    /// templated prompt. Stops early on an end-of-turn token.
    fn generate(&mut self, prompt: &str, max_new: usize) -> Result<String, AiError> {
        self.model.clear_kv_cache();

        let encoding = self
            .tokenizer
            .encode(prompt, false)
            .map_err(|e| AiError::Request(e.to_string()))?;
        let prompt_tokens = encoding.get_ids();
        if prompt_tokens.is_empty() {
            return Ok(String::new());
        }

        let input = Tensor::new(prompt_tokens, &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| AiError::Request(e.to_string()))?;
        let mut logits =
            self.model.forward(&input, 0).map_err(|e| AiError::Request(e.to_string()))?;
        let mut index_pos = prompt_tokens.len();

        let mut out = Vec::new();
        while out.len() < max_new {
            let next = argmax(&logits)?;
            if self.eos.contains(&next) {
                break;
            }
            out.push(next);
            let input = Tensor::new(&[next], &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(|e| AiError::Request(e.to_string()))?;
            logits = self
                .model
                .forward(&input, index_pos)
                .map_err(|e| AiError::Request(e.to_string()))?;
            index_pos += 1;
        }

        let text = self
            .tokenizer
            .decode(&out, true)
            .map_err(|e| AiError::Request(e.to_string()))?;
        Ok(text.trim().to_string())
    }

    fn encode(&self, text: &str) -> Result<Vec<u32>, AiError> {
        Ok(self
            .tokenizer
            .encode(text, false)
            .map_err(|e| AiError::Request(e.to_string()))?
            .get_ids()
            .to_vec())
    }

    /// Rank tools by scoring each tool name (plus a "none" option) as the answer
    /// to a choice prompt, then pick the argmax with a confidence/margin guard.
    /// This constrained scoring is far more reliable on a 0.5B model than free
    /// generation, which tends to collapse onto one id regardless of input.
    fn classify_scored(
        &mut self,
        input: &str,
        tools: &[(&str, &str, &str)],
    ) -> Result<Vec<Suggestion>, AiError> {
        // Candidates are the tool names; the last one is the "none" sentinel.
        let labels: Vec<&str> = tools
            .iter()
            .map(|(_, name, _)| *name)
            .chain(std::iter::once(NONE_LABEL))
            .collect();
        let none_idx = labels.len() - 1;

        let prompt = build_score_prompt(input, &labels);
        let prompt_tokens = self.encode(&prompt)?;

        let mut scores = Vec::with_capacity(labels.len());
        for label in &labels {
            let cont = self.encode(label)?;
            scores.push(self.score_continuation(&prompt_tokens, &cont)?);
        }
        let probs = softmax(&scores);

        let mut best = 0usize;
        for i in 1..probs.len() {
            if probs[i] > probs[best] {
                best = i;
            }
        }
        let best_p = probs[best];
        let second = probs
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != best)
            .map(|(_, &p)| p)
            .fold(0f32, f32::max);

        if best == none_idx || best_p < MIN_CONFIDENCE || best_p - second < MIN_MARGIN {
            return Ok(Vec::new());
        }
        Ok(vec![Suggestion {
            tool_id: tools[best].0.to_string(),
            confidence: best_p,
            label: super::AI_LABEL.to_string(),
        }])
    }

    /// Mean log-probability the model assigns to `cont_tokens` as the
    /// continuation of `prompt_tokens` — teacher-forced, one forward per
    /// continuation token. Length-normalized so longer labels aren't penalized;
    /// higher is a better fit.
    fn score_continuation(
        &mut self,
        prompt_tokens: &[u32],
        cont_tokens: &[u32],
    ) -> Result<f32, AiError> {
        if cont_tokens.is_empty() {
            return Ok(f32::NEG_INFINITY);
        }
        self.model.clear_kv_cache();
        let input = Tensor::new(prompt_tokens, &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| AiError::Request(e.to_string()))?;
        let mut logits =
            self.model.forward(&input, 0).map_err(|e| AiError::Request(e.to_string()))?;
        let mut index_pos = prompt_tokens.len();

        let mut total = 0f32;
        for (i, &tok) in cont_tokens.iter().enumerate() {
            total += token_logprob(&logits, tok)?;
            if i + 1 < cont_tokens.len() {
                let input = Tensor::new(&[tok], &self.device)
                    .and_then(|t| t.unsqueeze(0))
                    .map_err(|e| AiError::Request(e.to_string()))?;
                logits = self
                    .model
                    .forward(&input, index_pos)
                    .map_err(|e| AiError::Request(e.to_string()))?;
                index_pos += 1;
            }
        }
        Ok(total / cont_tokens.len() as f32)
    }
}

/// Log-probability of `token` under a `[1, vocab]` logits tensor.
fn token_logprob(logits: &Tensor, token: u32) -> Result<f32, AiError> {
    let v = logits
        .squeeze(0)
        .and_then(|t| t.to_vec1::<f32>())
        .map_err(|e| AiError::Request(e.to_string()))?;
    let idx = token as usize;
    if idx >= v.len() {
        return Err(AiError::Request("candidate token outside vocab".to_string()));
    }
    let max = v.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let sum_exp: f32 = v.iter().map(|&x| (x - max).exp()).sum();
    Ok(v[idx] - (max + sum_exp.ln()))
}

/// Numerically-stable softmax.
fn softmax(scores: &[f32]) -> Vec<f32> {
    let max = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let exps: Vec<f32> = scores.iter().map(|&s| (s - max).exp()).collect();
    let sum: f32 = exps.iter().sum();
    if sum == 0.0 {
        return vec![1.0 / scores.len() as f32; scores.len()];
    }
    exps.iter().map(|&e| e / sum).collect()
}

/// Build the choice prompt whose assistant continuation is one of `labels`.
fn build_score_prompt(input: &str, labels: &[&str]) -> String {
    let (clipped, truncated) = super::clip(input, super::MAX_INPUT_CHARS);
    let mut body = String::from("A developer pasted this text or request:\n\n");
    body.push_str(clipped);
    if truncated {
        body.push_str("\n[input truncated]");
    }
    body.push_str("\n\nWhich option best matches what the developer wants?\n\nOptions:\n");
    for l in labels {
        body.push_str("- ");
        body.push_str(l);
        body.push('\n');
    }
    body.push_str("\nBest option:");
    chat_prompt(SYSTEM, &body)
}

/// Greedy pick of the highest-logit token from a `[1, vocab]` tensor.
fn argmax(logits: &Tensor) -> Result<u32, AiError> {
    logits
        .squeeze(0)
        .and_then(|t| t.argmax(D::Minus1))
        .and_then(|t| t.to_scalar::<u32>())
        .map_err(|e| AiError::Request(e.to_string()))
}

/// Wrap a system and user turn in Qwen2.5's ChatML template, primed for the
/// assistant to respond.
fn chat_prompt(system: &str, user: &str) -> String {
    format!(
        "<|im_start|>system\n{system}<|im_end|>\n\
         <|im_start|>user\n{user}<|im_end|>\n\
         <|im_start|>assistant\n"
    )
}

/// Lock past a poisoned mutex: a panic during a prior load/inference shouldn't
/// wedge the provider for the rest of the session.
fn lock(m: &Mutex<Option<Engine>>) -> std::sync::MutexGuard<'_, Option<Engine>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_template_has_markers() {
        let p = chat_prompt("sys", "hi");
        assert!(p.starts_with("<|im_start|>system\nsys<|im_end|>"));
        assert!(p.contains("<|im_start|>user\nhi<|im_end|>"));
        assert!(p.ends_with("<|im_start|>assistant\n"));
    }

    #[test]
    fn not_ready_in_empty_dir() {
        let dir = std::env::temp_dir().join("tentakit-builtin-empty-test");
        let _ = std::fs::create_dir_all(&dir);
        assert!(!Builtin::is_ready(&dir));
    }

    #[test]
    fn device_label_none_before_load() {
        let b = Builtin::new(std::env::temp_dir().join("tentakit-nonexistent-models"));
        assert!(b.device_label().is_none());
    }

    #[test]
    fn softmax_sums_to_one_and_ranks() {
        let p = softmax(&[-1.0, -2.0, -0.5]);
        let sum: f32 = p.iter().sum();
        assert!((sum - 1.0).abs() < 1e-5);
        // Highest score → highest probability.
        assert!(p[2] > p[0] && p[0] > p[1]);
    }

    #[test]
    fn score_prompt_lists_labels_and_input() {
        let labels = ["Base64", "JWT Decode", NONE_LABEL];
        let p = build_score_prompt("decode this", &labels);
        assert!(p.contains("decode this"));
        for l in labels {
            assert!(p.contains(l), "prompt should list {l}");
        }
        assert!(p.ends_with("Best option:<|im_end|>\n<|im_start|>assistant\n"));
    }

    #[test]
    fn score_prompt_truncates_long_input() {
        let long = "z".repeat(super::super::MAX_INPUT_CHARS + 20);
        let p = build_score_prompt(&long, &["Base64", NONE_LABEL]);
        assert!(p.contains("[input truncated]"));
    }
}
