//! Safe wrapper around the sherpa-onnx C API, loaded at run time with `libloading` from
//! `<app>/tools/sherpa-onnx/` (see `scripts/fetch-sherpa-onnx.sh`).
//!
//! * [`SherpaRuntime`] — the loaded library, version-pinned to [`SHERPA_ONNX_VERSION`]; share the `Arc`.
//! * [`CtcRecognizer`] — offline NeMo CTC recognition (`kiku_speech::OfflineTranscriber`), `Send + Sync`.
//! * [`OfflineRecognizer`] — the other offline models (NeMo / Zipformer transducers with optional
//!   per-stream hotwords, SenseVoice, FireRedASR CTC, Paraformer), `Send + Sync`.
//! * [`SileroVad`] — streaming VAD (`kiku_speech::VoiceActivityDetector`), `Send`, one per stream.
//! * [`SpeakerEmbedder`] — speaker voiceprints (`kiku_speech::SpeakerEmbedder`), `Send + Sync`.
//!
//! All calls are synchronous and CPU-bound: run them from `spawn_blocking` or a dedicated thread.
//! Every native handle is freed in `Drop`; each wrapper holds the runtime `Arc`, so the library
//! outlives the handles. Errors carry stable codes ([`SherpaError::code`]) and convert into
//! `kiku_speech::SpeechError`.

mod ctc;
mod error;
mod ffi;
mod hotwords;
mod offline;
mod runtime;
mod speaker;
mod vad;

pub use ctc::{CtcModelConfig, CtcRecognizer};
pub use error::SherpaError;
pub use hotwords::{EncodedHotwords, HotwordEncoder};
pub use offline::{DEFAULT_HOTWORD_SCORE, OfflineModel, OfflineModelConfig, OfflineRecognizer};
pub use runtime::{LIBRARY_FILE_NAME, SherpaRuntime};
pub use speaker::{SpeakerEmbedder, SpeakerEmbedderConfig, cosine_similarity};
pub use vad::{SileroVad, VAD_WINDOW_SIZE, VadConfig};

/// The exact sherpa-onnx release the FFI declarations were copied from. Any other library is
/// refused at load time (struct layouts change between releases).
pub const SHERPA_ONNX_VERSION: &str = "2.0.4";

/// Sample rate of all audio passed to sherpa-onnx (16 kHz mono).
pub const SAMPLE_RATE: u32 = kiku_speech::SAMPLE_RATE;

/// Fbank feature dimension of the NeMo CTC models.
pub(crate) const FEATURE_DIM: i32 = 80;

#[cfg(test)]
mod tests {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    /// Documents the thread bounds the wrappers promise: the runtime, CTC recognizer and speaker
    /// embedder are shared across threads; a VAD is `Send` only (one stream, one thread).
    #[test]
    fn thread_bounds() {
        assert_send::<crate::SherpaRuntime>();
        assert_sync::<crate::SherpaRuntime>();
        assert_send::<crate::CtcRecognizer>();
        assert_sync::<crate::CtcRecognizer>();
        assert_send::<crate::OfflineRecognizer>();
        assert_sync::<crate::OfflineRecognizer>();
        assert_send::<crate::SpeakerEmbedder>();
        assert_sync::<crate::SpeakerEmbedder>();
        assert_send::<crate::SileroVad>();
    }
}
