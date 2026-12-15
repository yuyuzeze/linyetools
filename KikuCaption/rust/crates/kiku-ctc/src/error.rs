use kiku_speech::SpeechError;
use std::path::PathBuf;

/// A failure of the ort CTC path. [`CtcError::code`] is stable and becomes [`SpeechError::code`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CtcError {
    /// onnxruntime could not be opened, or a different file was opened earlier in this process.
    #[error("could not load onnxruntime from {path}: {message}")]
    RuntimeLoadFailed { path: PathBuf, message: String },
    #[error("model file not found: {0}")]
    ModelNotFound(PathBuf),
    #[error("could not load the CTC model {path}: {message}")]
    ModelLoadFailed { path: PathBuf, message: String },
    #[error("invalid tokens file {path}: {message}")]
    InvalidTokens { path: PathBuf, message: String },
    #[error("speech recognition failed: {0}")]
    DecodeFailed(String),
}

impl CtcError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::RuntimeLoadFailed { .. } => "onnxruntime_load_failed",
            Self::ModelNotFound(_) => "model_not_found",
            Self::ModelLoadFailed { .. } => "model_load_failed",
            Self::InvalidTokens { .. } => "model_load_failed",
            Self::DecodeFailed(_) => "decode_failed",
        }
    }
}

impl From<CtcError> for SpeechError {
    fn from(e: CtcError) -> Self {
        SpeechError::new(e.code(), e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_carried_into_speech_error() {
        let e: SpeechError = CtcError::ModelNotFound("m.onnx".into()).into();
        assert_eq!(e.code, "model_not_found");
        assert_eq!(CtcError::DecodeFailed("x".into()).code(), "decode_failed");
        assert_eq!(
            CtcError::RuntimeLoadFailed { path: "o".into(), message: "m".into() }.code(),
            "onnxruntime_load_failed"
        );
    }
}
