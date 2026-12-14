//! Whole-file transcription (post-meeting correction, the audio page's WAV recognition, CLI):
//! VAD segments -> optional speaker label -> local model or API -> captions in time order.
//!
//! The VAD runs inline in 1 s chunks (a few ms of CPU per second of audio), so only the
//! segments currently being transcribed are held in memory. Any transcription failure (local
//! model error, or an API request that failed after the transcriber's own retries) aborts the
//! whole file: a correction export with silent gaps would be worse than a clear error.

use crate::engines::{f32_to_i16, i16_to_f32, OfflineTranscriber, SegmentTranscriber, SpeechSegment, TranscribeContext, VadFactory};
use crate::speaker::{SpeakerConfig, SpeakerLabeler};
use crate::{SpeechError, SAMPLE_RATE};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// Who transcribes the segments.
#[derive(Clone)]
pub enum FileBackend {
    /// A loaded local model; segments run one at a time on a blocking thread.
    Local(Arc<dyn OfflineTranscriber>),
    /// The ASR API; at most `concurrency` requests in flight (at least 1).
    Api { transcriber: Arc<dyn SegmentTranscriber>, context: TranscribeContext, concurrency: usize },
}

/// One caption of a transcribed file. Times are relative to the start of the PCM.
#[derive(Debug, Clone, PartialEq)]
pub struct FileCaption {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
    pub speaker: Option<String>,
}

/// Progress callback: fraction of the audio transcribed, `0.0..=1.0`, monotonic.
pub type FileProgress = Arc<dyn Fn(f64) + Send + Sync>;

pub fn cancelled() -> SpeechError {
    SpeechError::new("cancelled", "Transcription was cancelled.")
}

/// Transcribes a whole 16 kHz mono buffer. Empty results are skipped; captions are returned in
/// time order. Cancellation returns the `cancelled` error.
pub async fn transcribe_file_pcm(
    pcm: &[i16],
    vad: VadFactory,
    backend: FileBackend,
    speakers: Option<SpeakerConfig>,
    cancel: CancellationToken,
    progress: FileProgress,
) -> Result<Vec<FileCaption>, SpeechError> {
    let mut detector = tokio::task::spawn_blocking(move || vad())
        .await
        .map_err(|e| SpeechError::new("internal", format!("VAD creation failed: {e}")))??;
    let mut run = FileRun {
        backend,
        labeler: speakers.as_ref().map(SpeakerLabeler::new),
        cancel,
        progress,
        total: Duration::from_secs_f64(pcm.len() as f64 / f64::from(SAMPLE_RATE)),
        reported: Duration::ZERO,
        captions: BTreeMap::new(),
        inflight: JoinSet::new(),
        next_seq: 0,
    };
    (run.progress)(0.0);
    for chunk in pcm.chunks(SAMPLE_RATE as usize) {
        if run.cancel.is_cancelled() {
            return Err(cancelled());
        }
        detector.accept(&i16_to_f32(chunk));
        while let Some(segment) = detector.pop() {
            run.process(segment).await?;
        }
    }
    detector.flush();
    while let Some(segment) = detector.pop() {
        run.process(segment).await?;
    }
    run.finish().await
}

type ApiResult = (u64, Duration, Duration, Option<String>, Result<String, SpeechError>);

struct FileRun {
    backend: FileBackend,
    labeler: Option<SpeakerLabeler>,
    cancel: CancellationToken,
    progress: FileProgress,
    total: Duration,
    reported: Duration,
    /// seq -> caption, so API results completing out of order still come out in time order.
    captions: BTreeMap<u64, FileCaption>,
    inflight: JoinSet<ApiResult>,
    next_seq: u64,
}

impl FileRun {
    async fn process(&mut self, segment: SpeechSegment) -> Result<(), SpeechError> {
        if segment.samples.is_empty() {
            return Ok(());
        }
        let (start, end) = (segment.start, segment.end());
        let samples: Arc<[f32]> = segment.samples.into();
        let speaker = match self.labeler.as_mut() {
            Some(labeler) => labeler.label_samples(samples.clone()).await,
            None => None,
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        match self.backend.clone() {
            FileBackend::Local(model) => {
                let job = tokio::task::spawn_blocking(move || model.transcribe(&samples));
                let text = tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => return Err(cancelled()),
                    joined = job => joined.map_err(|e| SpeechError::new("internal", e.to_string()))??,
                };
                self.record(seq, start, end, speaker, text);
            }
            FileBackend::Api { transcriber, context, concurrency } => {
                while self.inflight.len() >= concurrency.max(1) {
                    self.join_one().await?;
                }
                let pcm = f32_to_i16(&samples);
                self.inflight.spawn(async move {
                    let result = transcriber.transcribe(&pcm, &context).await;
                    (seq, start, end, speaker, result)
                });
            }
        }
        Ok(())
    }

    async fn join_one(&mut self) -> Result<(), SpeechError> {
        let joined = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => {
                self.inflight.abort_all();
                return Err(cancelled());
            }
            joined = self.inflight.join_next() => joined,
        };
        let Some(joined) = joined else { return Ok(()) };
        let (seq, start, end, speaker, result) = joined.map_err(|e| SpeechError::new("internal", e.to_string()))?;
        match result {
            Ok(text) => {
                self.record(seq, start, end, speaker, text);
                Ok(())
            }
            Err(e) => {
                self.inflight.abort_all();
                Err(e)
            }
        }
    }

    fn record(&mut self, seq: u64, start: Duration, end: Duration, speaker: Option<String>, text: String) {
        let text = text.trim();
        if !text.is_empty() {
            self.captions.insert(seq, FileCaption { start, end, text: text.to_string(), speaker });
        }
        if end > self.reported && !self.total.is_zero() {
            self.reported = end;
            (self.progress)((end.as_secs_f64() / self.total.as_secs_f64()).min(1.0));
        }
    }

    async fn finish(mut self) -> Result<Vec<FileCaption>, SpeechError> {
        while !self.inflight.is_empty() {
            self.join_one().await?;
        }
        (self.progress)(1.0);
        Ok(self.captions.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests::ThresholdVad;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Segment value -> text; 7 -> empty, 9 -> error. Lower values finish later (out of order).
    struct ByValue;

    impl OfflineTranscriber for ByValue {
        fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
            let v = f32_to_i16(&samples[..1])[0];
            match v {
                7 => Ok(" ".into()),
                9 => Err(SpeechError::new("model_error", "boom")),
                _ => Ok(format!("t{v}")),
            }
        }
    }

    #[async_trait]
    impl SegmentTranscriber for ByValue {
        async fn transcribe(&self, pcm: &[i16], context: &TranscribeContext) -> Result<String, SpeechError> {
            assert_eq!(context.language, "en");
            tokio::time::sleep(Duration::from_millis(100 * (10 - pcm[0].unsigned_abs() as u64))).await;
            OfflineTranscriber::transcribe(self, &i16_to_f32(pcm))
        }
    }

    fn audio(values: &[i16]) -> Vec<i16> {
        let mut pcm = Vec::new();
        for &v in values {
            pcm.extend(std::iter::repeat_n(v, 20_000));
            pcm.extend(std::iter::repeat_n(0, 8_000));
        }
        pcm
    }

    fn api(concurrency: usize) -> FileBackend {
        FileBackend::Api {
            transcriber: Arc::new(ByValue),
            context: TranscribeContext { language: "en".into(), ..Default::default() },
            concurrency,
        }
    }

    async fn run(pcm: &[i16], backend: FileBackend, speakers: Option<SpeakerConfig>) -> (Result<Vec<FileCaption>, SpeechError>, Vec<f64>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let progress: FileProgress = Arc::new(move |p| s.lock().unwrap().push(p));
        let result = transcribe_file_pcm(pcm, ThresholdVad::factory(), backend, speakers, CancellationToken::new(), progress).await;
        let seen = seen.lock().unwrap().clone();
        (result, seen)
    }

    #[tokio::test(start_paused = true)]
    async fn api_backend_keeps_time_order_and_skips_empty_results() {
        let (result, progress) = run(&audio(&[1, 2, 7, 3]), api(3), None).await;
        let captions = result.unwrap();
        let texts: Vec<_> = captions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["t1", "t2", "t3"]);
        assert_eq!(captions[1].start, Duration::from_millis(1_750));
        assert_eq!(captions[1].end, Duration::from_millis(3_000));
        assert!(progress.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(progress.last(), Some(&1.0));
    }

    #[tokio::test]
    async fn local_backend_labels_speakers() {
        let speakers = SpeakerConfig::new(Arc::new(crate::speaker::tests::SignEmbedder));
        let (result, _) = run(&audio(&[1, -2, 3]), FileBackend::Local(Arc::new(ByValue)), Some(speakers)).await;
        let got: Vec<_> = result.unwrap().into_iter().map(|c| format!("{}/{}", c.text, c.speaker.unwrap())).collect();
        assert_eq!(got, ["t1/S1", "t-2/S2", "t3/S1"]);
    }

    #[tokio::test(start_paused = true)]
    async fn failures_and_cancellation_abort_the_file() {
        assert_eq!(run(&audio(&[1, 9, 2]), api(2), None).await.0.unwrap_err().code, "model_error");
        assert_eq!(run(&audio(&[9]), FileBackend::Local(Arc::new(ByValue)), None).await.0.unwrap_err().code, "model_error");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = transcribe_file_pcm(&audio(&[1]), ThresholdVad::factory(), api(1), None, cancel, Arc::new(|_| {})).await;
        assert_eq!(err.unwrap_err().code, "cancelled");
    }
}
