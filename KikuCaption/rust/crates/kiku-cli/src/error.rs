//! Failures shown on stderr. Messages never include an API key.

use kiku_ai::ApiError;
use kiku_sherpa::SherpaError;
use kiku_speech::SpeechError;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct CliError {
    message: String,
}

impl CliError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl From<SherpaError> for CliError {
    fn from(value: SherpaError) -> Self {
        Self::new(value.to_string())
    }
}

impl From<kiku_ctc::CtcError> for CliError {
    fn from(value: kiku_ctc::CtcError) -> Self {
        Self::new(value.to_string())
    }
}

impl From<SpeechError> for CliError {
    fn from(value: SpeechError) -> Self {
        Self::new(value.to_string())
    }
}

impl From<ApiError> for CliError {
    fn from(value: ApiError) -> Self {
        Self::new(value.to_string())
    }
}
