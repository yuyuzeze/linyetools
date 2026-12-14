//! Online speaker labelling: a local voiceprint per finished utterance, clustered by cosine
//! similarity into "S1", "S2", ... Embeddings live only in memory for one meeting / file.

use crate::engines::{i16_to_f32, SpeakerEmbedder};
use crate::SAMPLE_RATE;
use std::sync::Arc;
use std::time::Duration;

/// Segments shorter than this are not embedded (their voiceprints are unreliable); they inherit
/// the label of the previous labelled segment (`None` before the first one) and never move a
/// centroid.
pub const MIN_SPEAKER_SEGMENT: Duration = Duration::from_secs(1);

/// Online clustering over L2-normalised embeddings with running-mean centroids.
///
/// For each embedding: the best cosine similarity to the existing centroids is computed. If it
/// is below `threshold` and fewer than `max_speakers` speakers exist, a new speaker is created;
/// otherwise the nearest speaker is chosen and its centroid updated.
#[derive(Debug, Clone)]
pub struct SpeakerClusterer {
    pub threshold: f32,
    pub max_speakers: usize,
    /// Sum of the normalised embeddings per speaker (the direction of the running mean).
    sums: Vec<Vec<f32>>,
    last: Option<usize>,
}

impl SpeakerClusterer {
    pub fn new(threshold: f32, max_speakers: usize) -> Self {
        Self { threshold, max_speakers: max_speakers.max(1), sums: Vec::new(), last: None }
    }

    pub fn speaker_count(&self) -> usize {
        self.sums.len()
    }

    /// Label of the most recently assigned speaker.
    pub fn last_label(&self) -> Option<String> {
        self.last.map(label)
    }

    /// Assigns one embedding to a speaker and returns its label. A zero / non-finite or
    /// dimension-mismatched embedding is ignored and yields [`Self::last_label`].
    pub fn assign(&mut self, embedding: &[f32]) -> Option<String> {
        let Some(v) = normalized(embedding) else { return self.last_label() };
        if self.sums.first().is_some_and(|s| s.len() != v.len()) {
            return self.last_label();
        }
        let best = self
            .sums
            .iter()
            .enumerate()
            .map(|(i, sum)| (i, cosine_to_centroid(sum, &v)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let index = match best {
            Some((i, sim)) if sim >= self.threshold || self.sums.len() >= self.max_speakers => i,
            _ => {
                self.sums.push(vec![0.0; v.len()]);
                self.sums.len() - 1
            }
        };
        for (s, x) in self.sums[index].iter_mut().zip(&v) {
            *s += x;
        }
        self.last = Some(index);
        Some(label(index))
    }
}

fn label(index: usize) -> String {
    format!("S{}", index + 1)
}

fn normalized(v: &[f32]) -> Option<Vec<f32>> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm.is_finite() && norm > 1e-12).then(|| v.iter().map(|x| x / norm).collect())
}

/// Cosine between a unit vector and the mean direction of a centroid sum.
fn cosine_to_centroid(sum: &[f32], unit: &[f32]) -> f32 {
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= 1e-12 {
        return -1.0;
    }
    sum.iter().zip(unit).map(|(a, b)| a * b).sum::<f32>() / norm
}

/// Speaker labelling configuration: the embedder plus the clustering parameters.
#[derive(Clone)]
pub struct SpeakerConfig {
    pub embedder: Arc<dyn SpeakerEmbedder>,
    /// Cosine similarity threshold for "same speaker" (appsettings `SpeakerThreshold`, 0.6).
    pub threshold: f32,
    /// appsettings `MaxSpeakers`, 8.
    pub max_speakers: usize,
}

impl SpeakerConfig {
    pub fn new(embedder: Arc<dyn SpeakerEmbedder>) -> Self {
        Self { embedder, threshold: 0.6, max_speakers: 8 }
    }
}

/// One meeting's / file's labeller: embeds on a blocking thread, clusters in order.
pub(crate) struct SpeakerLabeler {
    embedder: Arc<dyn SpeakerEmbedder>,
    clusterer: SpeakerClusterer,
}

impl SpeakerLabeler {
    pub(crate) fn new(config: &SpeakerConfig) -> Self {
        Self { embedder: config.embedder.clone(), clusterer: SpeakerClusterer::new(config.threshold, config.max_speakers) }
    }

    pub(crate) async fn label_pcm(&mut self, pcm: &[i16]) -> Option<String> {
        if is_short(pcm.len()) {
            return self.clusterer.last_label();
        }
        self.label_samples(Arc::from(i16_to_f32(pcm))).await
    }

    /// Labels one utterance (16 kHz f32 samples). Embedding failures are logged and yield the
    /// previous label, never an error: speaker labels are best-effort.
    pub(crate) async fn label_samples(&mut self, samples: Arc<[f32]>) -> Option<String> {
        if is_short(samples.len()) {
            return self.clusterer.last_label();
        }
        let embedder = self.embedder.clone();
        match tokio::task::spawn_blocking(move || embedder.embed(&samples)).await {
            Ok(Ok(embedding)) => self.clusterer.assign(&embedding),
            Ok(Err(e)) => {
                tracing::warn!(code = %e.code, "speaker embedding failed");
                self.clusterer.last_label()
            }
            Err(e) => {
                tracing::warn!(error = %e, "speaker embedding task failed");
                self.clusterer.last_label()
            }
        }
    }

    /// Blocking variant for callers already on a blocking thread.
    #[cfg(test)]
    pub(crate) fn label_blocking(&mut self, samples: &[f32]) -> Option<String> {
        if is_short(samples.len()) {
            return self.clusterer.last_label();
        }
        match self.embedder.embed(samples) {
            Ok(embedding) => self.clusterer.assign(&embedding),
            Err(e) => {
                tracing::warn!(code = %e.code, "speaker embedding failed");
                self.clusterer.last_label()
            }
        }
    }
}

fn is_short(samples: usize) -> bool {
    (samples as u128) * 1000 < MIN_SPEAKER_SEGMENT.as_millis() * SAMPLE_RATE as u128
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::SpeechError;

    #[test]
    fn clusters_by_cosine_and_caps_the_speaker_count() {
        let mut c = SpeakerClusterer::new(0.6, 2);
        assert_eq!(c.last_label(), None);
        assert_eq!(c.assign(&[1.0, 0.0, 0.0]).as_deref(), Some("S1"));
        // Same direction, different scale: same speaker.
        assert_eq!(c.assign(&[5.0, 0.4, 0.0]).as_deref(), Some("S1"));
        assert_eq!(c.assign(&[0.0, 1.0, 0.0]).as_deref(), Some("S2"));
        assert_eq!(c.assign(&[0.1, 0.9, 0.0]).as_deref(), Some("S2"));
        // A third voice exceeds max_speakers: goes to the nearest existing one.
        assert_eq!(c.assign(&[0.2, 0.0, 1.0]).as_deref(), Some("S1"));
        assert_eq!(c.speaker_count(), 2);
        assert_eq!(c.last_label().as_deref(), Some("S1"));
    }

    #[test]
    fn degenerate_embeddings_keep_the_previous_label() {
        let mut c = SpeakerClusterer::new(0.6, 8);
        assert_eq!(c.assign(&[0.0, 0.0]), None);
        assert_eq!(c.assign(&[0.0, 2.0]).as_deref(), Some("S1"));
        assert_eq!(c.assign(&[f32::NAN, 1.0]).as_deref(), Some("S1"));
        assert_eq!(c.assign(&[1.0, 0.0, 0.0]).as_deref(), Some("S1")); // wrong dimension
        assert_eq!(c.speaker_count(), 1);
    }

    #[test]
    fn running_mean_absorbs_drift() {
        let mut c = SpeakerClusterer::new(0.9, 8);
        assert_eq!(c.assign(&[1.0, 0.0]).as_deref(), Some("S1"));
        assert_eq!(c.assign(&[0.95, 0.31]).as_deref(), Some("S1")); // cos ≈ 0.95
        // cos to the first vector alone ≈ 0.85 (< 0.9) but ≈ 0.92 to the running mean.
        assert_eq!(c.assign(&[0.85, 0.53]).as_deref(), Some("S1"));
    }

    /// Embeds a segment as a one-hot vector selected by its first sample's sign.
    pub(crate) struct SignEmbedder;

    impl SpeakerEmbedder for SignEmbedder {
        fn embed(&self, samples: &[f32]) -> Result<Vec<f32>, SpeechError> {
            match samples.first() {
                Some(&s) if s > 0.0 => Ok(vec![1.0, 0.0]),
                Some(&s) if s < 0.0 => Ok(vec![0.0, 1.0]),
                _ => Err(SpeechError::new("embed_failed", "silent")),
            }
        }
    }

    #[tokio::test]
    async fn short_segments_inherit_and_failures_are_not_fatal() {
        let mut l = SpeakerLabeler::new(&SpeakerConfig::new(Arc::new(SignEmbedder)));
        assert_eq!(l.label_pcm(&[-100; 8_000]).await, None); // short, nothing yet
        assert_eq!(l.label_pcm(&[100; 16_000]).await.as_deref(), Some("S1"));
        assert_eq!(l.label_pcm(&[-100; 16_000]).await.as_deref(), Some("S2"));
        assert_eq!(l.label_pcm(&[100; 4_000]).await.as_deref(), Some("S2")); // short: previous
        assert_eq!(l.label_pcm(&[0; 16_000]).await.as_deref(), Some("S2")); // embed error: previous
        assert_eq!(l.label_blocking(&[0.5; 16_000]).as_deref(), Some("S1"));
    }
}
