//! Speech-recognition core for KikuCaption, backed by whisper.cpp (via `whisper-rs`).
//!
//! This crate is UI- and transport-agnostic: it loads a GGML Whisper model once and transcribes
//! 16 kHz mono f32 buffers into timestamped segments. `kiku-worker` exposes it over the existing
//! JSON Lines protocol; a future Rust UI can link it directly.

use std::path::{Path, PathBuf};

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState};

/// Sample rate every buffer passed to [`Recognizer::transcribe`] must use.
pub const SAMPLE_RATE: u32 = 16_000;

/// Upper bound on the joined prompt (initial prompt + hotwords), in characters. whisper.cpp keeps
/// only the last `n_text_ctx / 2` prompt tokens anyway; capping here keeps the most important part
/// (the start of the domain prompt) instead of silently losing it.
const MAX_PROMPT_CHARS: usize = 600;

#[derive(Debug, thiserror::Error)]
pub enum AsrError {
    #[error("model file not found: {0}")]
    ModelNotFound(PathBuf),
    #[error("whisper.cpp error: {0}")]
    Whisper(#[from] whisper_rs::WhisperError),
}

/// Everything needed to load a model and decode with it.
#[derive(Debug, Clone)]
pub struct RecognizerConfig {
    pub model_path: PathBuf,
    /// Beam width; 1 means greedy decoding.
    pub beam_size: u32,
    /// CPU threads for decoding; 0 picks a sensible default.
    pub threads: u32,
    pub use_gpu: bool,
    pub initial_prompt: Option<String>,
    /// Domain terms. whisper.cpp has no separate hotwords API, so they are appended to the prompt.
    pub hotwords: Vec<String>,
}

/// One recognised segment, times in seconds relative to the start of the buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Mean token probability in [0, 1]; `None` when the segment has no tokens.
    pub confidence: Option<f64>,
}

pub struct Recognizer {
    // `state` borrows nothing from `ctx` at the type level, but whisper.cpp requires the context
    // to outlive every state created from it; keep both together and drop state first.
    state: WhisperState,
    _ctx: WhisperContext,
    beam_size: u32,
    threads: u32,
    prompt: Option<String>,
}

impl Recognizer {
    pub fn load(config: &RecognizerConfig) -> Result<Self, AsrError> {
        if !config.model_path.is_file() {
            return Err(AsrError::ModelNotFound(config.model_path.clone()));
        }

        let mut params = WhisperContextParameters::default();
        params.use_gpu(config.use_gpu);
        let ctx = WhisperContext::new_with_params(&config.model_path, params)?;
        let state = ctx.create_state()?;

        Ok(Self {
            state,
            _ctx: ctx,
            beam_size: config.beam_size.max(1),
            threads: if config.threads == 0 { default_threads() } else { config.threads },
            prompt: build_prompt(config.initial_prompt.as_deref(), &config.hotwords),
        })
    }

    /// The prompt actually sent to whisper.cpp (initial prompt + hotwords, capped).
    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    /// Transcribe a complete 16 kHz mono buffer. `language` is an ISO code such as `ja` or `zh`.
    pub fn transcribe(&mut self, audio: &[f32], language: &str) -> Result<Vec<Segment>, AsrError> {
        if audio.is_empty() {
            return Ok(Vec::new());
        }

        let strategy = if self.beam_size > 1 {
            SamplingStrategy::BeamSearch { beam_size: self.beam_size as i32, patience: -1.0 }
        } else {
            SamplingStrategy::Greedy { best_of: 1 }
        };
        let mut params = FullParams::new(strategy);
        params.set_language(Some(language));
        params.set_n_threads(self.threads as i32);
        // Each call is an independent re-transcription of the whole utterance (the C# side owns the
        // buffer), so never carry decoder context between calls.
        params.set_no_context(true);
        params.set_suppress_blank(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        if let Some(prompt) = self.prompt.as_deref() {
            params.set_initial_prompt(prompt);
        }

        self.state.full(params, audio)?;

        let mut segments = Vec::new();
        for i in 0..self.state.full_n_segments() {
            let Some(seg) = self.state.get_segment(i) else { continue };
            let text = seg.to_str_lossy()?.trim().to_string();
            if text.is_empty() {
                continue;
            }

            let mut sum = 0.0f64;
            let mut count = 0u32;
            for t in 0..seg.n_tokens() {
                if let Some(token) = seg.get_token(t) {
                    sum += f64::from(token.token_probability());
                    count += 1;
                }
            }

            segments.push(Segment {
                start: seg.start_timestamp() as f64 / 100.0,
                end: seg.end_timestamp() as f64 / 100.0,
                text,
                confidence: (count > 0).then(|| round4((sum / f64::from(count)).clamp(0.0, 1.0))),
            });
        }
        Ok(segments)
    }
}

/// Route whisper.cpp / ggml logging into the (unset) `log` facade so it stays off the console.
pub fn install_logging_hooks() {
    whisper_rs::install_logging_hooks();
}

/// Convert little-endian int16 PCM bytes to f32 samples in [-1, 1).
pub fn pcm16le_to_f32(pcm: &[u8]) -> Vec<f32> {
    pcm.chunks_exact(2)
        .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
        .collect()
}

/// Joins the domain prompt and hotwords into one whisper.cpp prompt, deduplicated and capped.
pub fn build_prompt(initial_prompt: Option<&str>, hotwords: &[String]) -> Option<String> {
    let mut prompt = initial_prompt.map(str::trim).unwrap_or_default().to_string();

    let mut seen = std::collections::HashSet::new();
    let terms: Vec<&str> = hotwords
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty() && seen.insert(h.to_string()))
        .collect();
    if !terms.is_empty() {
        if !prompt.is_empty() {
            prompt.push(' ');
        }
        prompt.push_str(&terms.join("、"));
    }

    if prompt.chars().count() > MAX_PROMPT_CHARS {
        prompt = prompt.chars().take(MAX_PROMPT_CHARS).collect();
    }
    (!prompt.is_empty()).then_some(prompt)
}

/// Resolve a model name like `small` to a GGML file inside `model_dir`, preferring quantized
/// builds that match the old faster-whisper `int8` default. An existing file path is used as-is.
/// The host may also pass a faster-whisper directory (e.g. `...\faster-whisper-small`); its size
/// is recognised via [`canonical_model_size`].
pub fn resolve_model(name: &str, model_dir: Option<&Path>) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.is_file() {
        return Some(direct.to_path_buf());
    }
    let dir = model_dir?;
    let size = canonical_model_size(name);
    ["-q8_0", "-q5_1", "-q5_0", ""]
        .iter()
        .map(|suffix| dir.join(format!("ggml-{size}{suffix}.bin")))
        .find(|p| p.is_file())
}

/// Maps any model identifier (name, faster-whisper repo id or directory path) to a whisper.cpp
/// size name such as `small` or `large-v3-turbo`. Unknown identifiers are returned unchanged.
pub fn canonical_model_size(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|f| f.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| name.to_lowercase());
    const SIZES: [&str; 8] =
        ["large-v3-turbo", "large-v3", "large-v2", "large", "medium", "small", "base", "tiny"];
    SIZES
        .iter()
        .find(|s| base.contains(*s))
        .map_or(base.clone(), |s| (*s).to_string())
}

fn default_threads() -> u32 {
    std::thread::available_parallelism()
        .map(|n| (n.get() as u32).clamp(1, 8))
        .unwrap_or(4)
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_conversion_scales_int16() {
        let pcm = [0x00, 0x80, 0x00, 0x00, 0xFF, 0x7F];
        assert_eq!(pcm16le_to_f32(&pcm), vec![-1.0, 0.0, 32767.0 / 32768.0]);
    }

    #[test]
    fn pcm_conversion_ignores_trailing_odd_byte() {
        assert_eq!(pcm16le_to_f32(&[0x00, 0x00, 0x01]).len(), 1);
    }

    #[test]
    fn prompt_joins_dedupes_and_skips_blanks() {
        let hot = vec!["施策".into(), " ".into(), "DMO".into(), "施策".into()];
        assert_eq!(build_prompt(Some(" 会議の字幕。 "), &hot).as_deref(), Some("会議の字幕。 施策、DMO"));
        assert_eq!(build_prompt(None, &hot).as_deref(), Some("施策、DMO"));
        assert_eq!(build_prompt(Some("  "), &[]), None);
    }

    #[test]
    fn prompt_is_capped_by_characters() {
        let long = "あ".repeat(MAX_PROMPT_CHARS + 50);
        assert_eq!(build_prompt(Some(&long), &[]).unwrap().chars().count(), MAX_PROMPT_CHARS);
    }

    #[test]
    fn resolve_model_prefers_q8_then_plain() {
        let dir = std::env::temp_dir().join(format!("kiku-asr-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ggml-small.bin"), b"x").unwrap();
        assert_eq!(resolve_model("small", Some(&dir)), Some(dir.join("ggml-small.bin")));
        std::fs::write(dir.join("ggml-small-q8_0.bin"), b"x").unwrap();
        assert_eq!(resolve_model("small", Some(&dir)), Some(dir.join("ggml-small-q8_0.bin")));
        assert_eq!(resolve_model("medium", Some(&dir)), None);
        let ct2_dir = r"C:\models\whisper\models--Systran--faster-whisper-small";
        assert_eq!(resolve_model(ct2_dir, Some(&dir)), Some(dir.join("ggml-small-q8_0.bin")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canonical_sizes() {
        assert_eq!(canonical_model_size("small"), "small");
        assert_eq!(canonical_model_size("Systran/faster-whisper-medium"), "medium");
        assert_eq!(canonical_model_size(r"D:\m\faster-whisper-large-v3-turbo"), "large-v3-turbo");
        assert_eq!(canonical_model_size("custom"), "custom");
    }
}
