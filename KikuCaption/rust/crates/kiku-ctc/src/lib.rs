//! Local NeMo CTC recognition with hotword biasing.
//!
//! sherpa-onnx 2.0.4 only greedy-decodes offline CTC models (no hotwords), so for a non-empty
//! dictionary the app runs the same CTC ONNX model itself:
//!
//! * [`fbank`] — the exact frontend sherpa-onnx uses for NeMo CTC models (kaldi-native-fbank
//!   1.23.3 options, per_feature normalisation).
//! * [`CtcModel`] — the ONNX session, through `ort` with `load-dynamic`, opened from the **same**
//!   onnxruntime library file sherpa-onnx loads (pass its full path; see
//!   `kiku_sherpa::SherpaRuntime::onnxruntime_path`).
//! * [`ContextGraph`] — Aho-Corasick hotword graph with sherpa-onnx `ContextGraph` semantics.
//! * [`decode`] — greedy and CTC prefix beam search with hotword bonuses and a guard that refunds
//!   an unfinished hotword prefix after a few idle frames.
//! * [`HotwordCtcRecognizer`] — `kiku_speech::OfflineTranscriber` tying it together.
//! * [`build_local_recognizer`] — the local recognizer of a catalog model (sherpa-onnx, or the
//!   above for NeMo CTC with hotwords), shared by the app and the CLI.
//!
//! Decoding stops at `num_frames / subsampling_factor` output frames like sherpa-onnx, so greedy
//! output stays comparable with the sherpa path (the int8 model is numerically chaotic at
//! near-ties, so the two agree on CER, not character for character).

mod context_graph;
pub mod decode;
mod error;
pub mod fbank;
mod hotwords;
mod local;
mod model;
mod recognizer;
mod tokens;

pub use context_graph::{ContextGraph, ContextState};
pub use decode::{BeamOptions, greedy, prefix_beam_search};
pub use error::CtcError;
pub use hotwords::{HotwordEntry, encode_hotwords, parse_hotword};
pub use local::{LocalDecoder, LocalModelSpec, LocalRecognizer, build_local_recognizer, offline_model};
pub use model::{CtcModel, LogProbs, init_onnxruntime};
pub use recognizer::{HotwordCtcConfig, HotwordCtcRecognizer};
pub use tokens::TokenTable;

/// 16 kHz mono input, like the rest of the app.
pub const SAMPLE_RATE: u32 = kiku_speech::SAMPLE_RATE;

/// Default boost per hotword token (natural-log units), measured in
/// `asr-bench/hotwords/research/REPORT.md`.
pub const DEFAULT_HOTWORD_SCORE: f32 = 3.0;
