//! The engine interface: one utterance in (16 kHz mono PCM, then [`AudioIn::End`]), translated
//! text and 24 kHz speech out.
//!
//! An engine call handles exactly one utterance and returns when all of its output has been sent.
//! Cancellation is by dropping the future (the session aborts the task) or by closing the audio
//! channel without `End`, which an engine treats as [`crate::VoiceError::Cancelled`].

use crate::VoiceError;
use async_trait::async_trait;
use tokio::sync::mpsc;

/// Microphone input for one utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioIn {
    /// 16 kHz mono samples (the pre-roll first, then live audio).
    Pcm(Vec<i16>),
    /// The key was released: no more audio.
    End,
}

/// Output while an utterance is processed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// Recognized source text so far (partial) or final.
    SourceText { text: String, is_final: bool },
    /// Translated text so far (partial) or final.
    TranslatedText { text: String, is_final: bool },
    /// Translated speech, mono at [`crate::OUTPUT_RATE`].
    Audio(Vec<i16>),
}

/// The final texts of one utterance.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineOutcome {
    pub source_text: String,
    pub translated_text: String,
    /// The engine produced audio (an outcome with text but no audio is still a success).
    pub had_audio: bool,
}

#[async_trait]
pub trait VoiceEngine: Send + Sync {
    /// Short name for logs (`livetranslate`, `pipeline`).
    fn name(&self) -> &'static str;

    /// Processes one utterance. `target_language` is the language for this utterance (`en`, `ja`
    /// or `zh`). An engine must not send `auto` to its service.
    async fn run(
        &self,
        audio: mpsc::UnboundedReceiver<AudioIn>,
        out: mpsc::UnboundedSender<EngineEvent>,
        target_language: String,
    ) -> Result<EngineOutcome, VoiceError>;
}

/// Reads audio until `End`; `Err(Cancelled)` when the channel closes first.
pub async fn collect_utterance(audio: &mut mpsc::UnboundedReceiver<AudioIn>) -> Result<Vec<i16>, VoiceError> {
    let mut pcm = Vec::new();
    loop {
        match audio.recv().await {
            Some(AudioIn::Pcm(p)) => pcm.extend_from_slice(&p),
            Some(AudioIn::End) => return Ok(pcm),
            None => return Err(VoiceError::Cancelled),
        }
    }
}

/// Joins text pieces: no separator between CJK (or Thai…) characters, a space otherwise.
pub fn join_text(a: &str, b: &str) -> String {
    let (a, b) = (a.trim_end(), b.trim_start());
    if a.is_empty() {
        return b.to_string();
    }
    if b.is_empty() {
        return a.to_string();
    }
    let wide = |c: char| (c as u32) >= 0x2E80;
    let last = a.chars().last().unwrap();
    let first = b.chars().next().unwrap();
    if wide(last) || wide(first) { format!("{a}{b}") } else { format!("{a} {b}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn collects_until_end_or_cancel() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(AudioIn::Pcm(vec![1, 2])).unwrap();
        tx.send(AudioIn::Pcm(vec![3])).unwrap();
        tx.send(AudioIn::End).unwrap();
        assert_eq!(collect_utterance(&mut rx).await.unwrap(), vec![1, 2, 3]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(AudioIn::Pcm(vec![1])).unwrap();
        drop(tx);
        assert_eq!(collect_utterance(&mut rx).await.unwrap_err(), VoiceError::Cancelled);
    }

    #[test]
    fn joins_text_by_script() {
        assert_eq!(join_text("Hello.", "How are you?"), "Hello. How are you?");
        assert_eq!(join_text("你好。", "今天"), "你好。今天");
        assert_eq!(join_text("", " x"), "x");
        assert_eq!(join_text("a ", ""), "a");
    }
}
