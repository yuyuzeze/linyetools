use kiku_speech::SpeechError;
use std::path::PathBuf;

/// A sherpa-onnx failure. [`SherpaError::code`] is stable and becomes [`SpeechError::code`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SherpaError {
    /// The shared library (or one of its dependencies / symbols) could not be loaded.
    #[error("could not load the sherpa-onnx runtime from {path}: {message}")]
    LoadFailed { path: PathBuf, message: String },
    /// The library loaded but is not the version the FFI declarations were written for.
    #[error(
        "sherpa-onnx {found} found in {path}, but this build needs exactly {expected}; run scripts/fetch-sherpa-onnx.sh"
    )]
    VersionMismatch {
        path: PathBuf,
        expected: String,
        found: String,
    },
    #[error("model file not found: {0}")]
    ModelNotFound(PathBuf),
    /// sherpa-onnx rejected the config or failed to create the model session.
    #[error("could not load the {kind} model {path}")]
    ModelLoadFailed { kind: &'static str, path: PathBuf },
    /// A path that cannot be passed to the C API (interior NUL byte).
    #[error("invalid path: {0}")]
    InvalidPath(PathBuf),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("speech recognition failed: {0}")]
    DecodeFailed(String),
    #[error("speaker embedding failed: {0}")]
    EmbeddingFailed(String),
}

impl SherpaError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::LoadFailed { .. } => "sherpa_load_failed",
            Self::VersionMismatch { .. } => "sherpa_version_mismatch",
            Self::ModelNotFound(_) => "model_not_found",
            Self::ModelLoadFailed { .. } => "model_load_failed",
            Self::InvalidPath(_) => "invalid_path",
            Self::InvalidInput(_) => "invalid_input",
            Self::DecodeFailed(_) => "decode_failed",
            Self::EmbeddingFailed(_) => "embedding_failed",
        }
    }
}

impl From<SherpaError> for SpeechError {
    fn from(e: SherpaError) -> Self {
        SpeechError::new(e.code(), e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable_and_carried_into_speech_error() {
        let cases = [
            (
                SherpaError::LoadFailed {
                    path: "x".into(),
                    message: "m".into(),
                },
                "sherpa_load_failed",
            ),
            (
                SherpaError::VersionMismatch {
                    path: "x".into(),
                    expected: "1".into(),
                    found: "2".into(),
                },
                "sherpa_version_mismatch",
            ),
            (
                SherpaError::ModelNotFound("m.onnx".into()),
                "model_not_found",
            ),
            (
                SherpaError::ModelLoadFailed {
                    kind: "CTC",
                    path: "m.onnx".into(),
                },
                "model_load_failed",
            ),
            (SherpaError::InvalidPath("a".into()), "invalid_path"),
            (SherpaError::InvalidInput("i".into()), "invalid_input"),
            (SherpaError::DecodeFailed("d".into()), "decode_failed"),
            (SherpaError::EmbeddingFailed("e".into()), "embedding_failed"),
        ];
        for (error, code) in cases {
            let message = error.to_string();
            let speech: SpeechError = error.into();
            assert_eq!(speech.code, code);
            assert_eq!(speech.message, message);
        }
    }

    #[test]
    fn version_mismatch_message_names_both_versions_and_the_fix() {
        let e = SherpaError::VersionMismatch {
            path: "tools/sherpa-onnx".into(),
            expected: "2.0.4".into(),
            found: "1.12.1".into(),
        };
        let text = e.to_string();
        assert!(
            text.contains("2.0.4") && text.contains("1.12.1") && text.contains("fetch-sherpa-onnx")
        );
    }
}
