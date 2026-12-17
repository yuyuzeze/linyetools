//! Online speaker labelling: a local voiceprint per finished utterance, clustered by cosine
//! similarity into "S1", "S2", ... The clusterer keeps every embedding in memory for one meeting
//! or file. Remembering a named voice on disk is opt-in and lives outside this crate; it only
//! observes [`ClusterNote`]s.

use crate::engines::SpeakerEmbedder;
use crate::SAMPLE_RATE;
use std::sync::Arc;
use std::time::Duration;

/// Segments shorter than this are not embedded (their voiceprints are unreliable); they inherit
/// the label of the previous labelled segment (`None` before the first one) and never move a
/// centroid.
pub const MIN_SPEAKER_SEGMENT: Duration = Duration::from_secs(1);

/// A centroid update is worth matching against remembered voices when its direction moves this
/// far: cosine with the previous centroid drops below 0.99 (about 8°). Smaller steps, which are
/// the common case once a cluster has a few utterances, do not trigger a comparison.
pub const CENTROID_NOTABLE_COSINE: f32 = 0.99;

/// Fired after an embedding is accepted into a cluster. Matching remembered names should run
/// only when [`Self::created`] or [`Self::notable`] is set; the centroid is still current either way.
#[derive(Debug, Clone)]
pub struct ClusterNote {
    pub label: String,
    /// L2-normalised running-mean centroid.
    pub centroid: Vec<f32>,
    /// Embeddings merged into `centroid` (the enrollment weight).
    pub weight: u32,
    pub created: bool,
    pub notable: bool,
}

/// Called on the labelling task after each accepted embedding. Must stay cheap: copy the centroid
/// and, when `created || notable`, hand the note to another task. Do not run file or DPAPI work here.
pub type SpeakerNotify = std::sync::Arc<dyn Fn(ClusterNote) + Send + Sync>;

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
    counts: Vec<u32>,
    last: Option<usize>,
}

impl SpeakerClusterer {
    pub fn new(threshold: f32, max_speakers: usize) -> Self {
        Self { threshold, max_speakers: max_speakers.max(1), sums: Vec::new(), counts: Vec::new(), last: None }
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
        self.assign_tracking(embedding).0
    }

    /// Like [`Self::assign`], plus a [`ClusterNote`] when the embedding was accepted.
    pub fn assign_tracking(&mut self, embedding: &[f32]) -> (Option<String>, Option<ClusterNote>) {
        let Some(v) = normalized(embedding) else { return (self.last_label(), None) };
        if self.sums.first().is_some_and(|s| s.len() != v.len()) {
            return (self.last_label(), None);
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
                self.counts.push(0);
                self.sums.len() - 1
            }
        };
        let created = self.counts[index] == 0;
        let previous = if created { None } else { unit(&self.sums[index]) };
        for (s, x) in self.sums[index].iter_mut().zip(&v) {
            *s += x;
        }
        self.counts[index] = self.counts[index].saturating_add(1);
        self.last = Some(index);
        let Some(centroid) = unit(&self.sums[index]) else {
            return (Some(label(index)), None);
        };
        let notable = created
            || previous.as_ref().is_none_or(|prev| dot(prev, &centroid) < CENTROID_NOTABLE_COSINE);
        let note = ClusterNote {
            label: label(index),
            centroid,
            weight: self.counts[index],
            created,
            notable,
        };
        (Some(note.label.clone()), Some(note))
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
fn cosine_to_centroid(sum: &[f32], unit_vec: &[f32]) -> f32 {
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= 1e-12 {
        return -1.0;
    }
    sum.iter().zip(unit_vec).map(|(a, b)| a * b).sum::<f32>() / norm
}

fn unit(sum: &[f32]) -> Option<Vec<f32>> {
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm.is_finite() && norm > 1e-12).then(|| sum.iter().map(|x| x / norm).collect())
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Speaker labelling configuration: the embedder plus the clustering parameters.
#[derive(Clone)]
pub struct SpeakerConfig {
    pub embedder: Arc<dyn SpeakerEmbedder>,
    /// Cosine similarity threshold for "same speaker" (appsettings `SpeakerThreshold`, 0.6).
    pub threshold: f32,
    /// appsettings `MaxSpeakers`, 8.
    pub max_speakers: usize,
    /// Optional observer for remembered-voice matching. Unset for file transcription and for
    /// meetings that must stay voiceprint-free.
    pub notify: Option<SpeakerNotify>,
}

impl SpeakerConfig {
    pub fn new(embedder: Arc<dyn SpeakerEmbedder>) -> Self {
        Self { embedder, threshold: 0.6, max_speakers: 8, notify: None }
    }
}

/// One meeting's / file's labeller: embeds on a blocking thread, clusters in order.
pub(crate) struct SpeakerLabeler {
    embedder: Arc<dyn SpeakerEmbedder>,
    clusterer: SpeakerClusterer,
    notify: Option<SpeakerNotify>,
}

impl SpeakerLabeler {
    pub(crate) fn new(config: &SpeakerConfig) -> Self {
        Self {
            embedder: config.embedder.clone(),
            clusterer: SpeakerClusterer::new(config.threshold, config.max_speakers),
            notify: config.notify.clone(),
        }
    }

    /// Labels one utterance (16 kHz f32 samples). Embedding failures are logged and yield the
    /// previous label, never an error: speaker labels are best-effort.
    pub(crate) async fn label_samples(&mut self, samples: Arc<[f32]>) -> Option<String> {
        if is_short(samples.len()) {
            return self.clusterer.last_label();
        }
        let embedder = self.embedder.clone();
        match tokio::task::spawn_blocking(move || embedder.embed(&samples)).await {
            Ok(Ok(embedding)) => self.accept(&embedding),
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
            Ok(embedding) => self.accept(&embedding),
            Err(e) => {
                tracing::warn!(code = %e.code, "speaker embedding failed");
                self.clusterer.last_label()
            }
        }
    }

    fn accept(&mut self, embedding: &[f32]) -> Option<String> {
        let (label, note) = self.clusterer.assign_tracking(embedding);
        if let Some(note) = note
            && let Some(notify) = &self.notify
        {
            notify(note);
        }
        label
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
    fn notes_fire_when_a_cluster_is_created_or_its_centroid_moves() {
        let mut c = SpeakerClusterer::new(0.6, 8);
        let (label, note) = c.assign_tracking(&[1.0, 0.0]);
        assert_eq!(label.as_deref(), Some("S1"));
        let note = note.unwrap();
        assert!(note.created && note.notable && note.weight == 1);

        // Almost the same direction: the centroid barely moves, so matching can wait.
        let (_, quiet) = c.assign_tracking(&[1.0, 0.01]);
        let quiet = quiet.unwrap();
        assert!(!quiet.created && !quiet.notable && quiet.weight == 2);

        // Still the same speaker (cos ≈ 0.71) but the centroid turns. That is worth another match.
        let (_, moved) = c.assign_tracking(&[0.71, 0.71]);
        let moved = moved.unwrap();
        assert_eq!(moved.label, "S1");
        assert!(!moved.created && moved.notable);

        let mut notable = 0;
        let mut c = SpeakerClusterer::new(0.6, 8);
        for _ in 0..30 {
            if c.assign_tracking(&[1.0, 0.02]).1.is_some_and(|n| n.notable) {
                notable += 1;
            }
        }
        assert!(notable < 5, "a stable voice notified {notable} times in 30 utterances");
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
        let pcm = |v: i16, n: usize| Arc::<[f32]>::from(crate::i16_to_f32(&vec![v; n]));
        assert_eq!(l.label_samples(pcm(-100, 8_000)).await, None); // short, nothing yet
        assert_eq!(l.label_samples(pcm(100, 16_000)).await.as_deref(), Some("S1"));
        assert_eq!(l.label_samples(pcm(-100, 16_000)).await.as_deref(), Some("S2"));
        assert_eq!(l.label_samples(pcm(100, 4_000)).await.as_deref(), Some("S2")); // short: previous
        assert_eq!(l.label_samples(pcm(0, 16_000)).await.as_deref(), Some("S2")); // embed error: previous
        assert_eq!(l.label_blocking(&[0.5; 16_000]).as_deref(), Some("S1"));
    }
}
