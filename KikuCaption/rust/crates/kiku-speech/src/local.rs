//! Loads a local CTC model ([`crate::OfflineTranscriber`]) for the VAD pipeline and the prewarmer.
//! The load itself is blocking; callers run it on a blocking thread.

use crate::engines::OfflineTranscriber;
use crate::{SpeechError, SpeechOptions};
use std::sync::Arc;

/// Loads the local model for a set of options. Blocking (model load).
pub type TranscriberLoader =
    Arc<dyn Fn(&SpeechOptions) -> Result<Arc<dyn OfflineTranscriber>, SpeechError> + Send + Sync>;
