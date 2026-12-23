//! Named speaker voiceprints, remembered across meetings when the user opts in.
//!
//! The file is `%LOCALAPPDATA%\KikuCaption\voiceprints.bin`: a DPAPI blob (current Windows user)
//! around a JSON document of embeddings. Audio is never stored. A missing file is an empty book.
//! Saving an empty book deletes the file.
//!
//! Clustering inside one meeting treats cosine 0.6 as "same speaker" ([`kiku_speech`] is not a
//! dependency of this crate; that constant lives with the clusterer). Attaching a person's name
//! with no confirmation is a worse mistake than leaving the label as 说话人 N, so recognition
//! requires [`RECOGNITION_THRESHOLD`] (0.75). That is 0.15 above the clustering bar: a borderline
//! voice the clusterer might still split stays unnamed.

use crate::dpapi;
use crate::user::{user_data_dir, write_atomic};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Cosine similarity required to show a remembered name. See the module docs.
pub const RECOGNITION_THRESHOLD: f32 = 0.75;

const FILE_VERSION: u32 = 1;
const ENTROPY: &[u8] = b"KikuCaption.Voiceprints.v1";
/// One long meeting should not drown out every earlier enrollment.
const MAX_WEIGHT: u32 = 32;
/// Representative embeddings kept per person (one per enrollment, usually one per meeting).
const MAX_SAMPLES: usize = 8;
const MAX_PROFILES: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum VoiceprintError {
    #[error("无法加密声纹。")]
    Encrypt,
    #[error("无法解密已保存的声纹（可能属于其他 Windows 用户或已损坏）。")]
    Decrypt,
    #[error("声纹文件无法读取。")]
    Parse,
    #[error("名字不能为空。")]
    EmptyName,
    #[error("没有这个说话人。")]
    NotFound,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Whether this meeting may read or write voiceprints.
///
/// Single-presenter meetings stay voiceprint-free: they neither enroll nor recognize. The switch
/// also does nothing while speaker labels are off, because there is no embedding to remember.
pub fn voiceprints_allowed(remember: bool, speaker_labels: bool, meeting_type: &str) -> bool {
    remember && speaker_labels && !is_single(meeting_type)
}

fn is_single(meeting_type: &str) -> bool {
    meeting_type.trim().eq_ignore_ascii_case("single")
}

/// Collapses whitespace the same way `speakers.json` names do, so the profile key matches the label.
pub fn normalize_name(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Sample {
    #[serde(rename = "meetingId")]
    meeting_id: String,
    label: String,
    weight: u32,
    embedding: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Profile {
    name: String,
    #[serde(rename = "updatedAtMs")]
    updated_at_ms: i64,
    samples: Vec<Sample>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct FileBody {
    version: u32,
    profiles: Vec<Profile>,
}

/// One remembered person, as the settings list shows them.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceprintInfo {
    pub name: String,
    pub updated_at_ms: i64,
    pub meeting_count: u32,
}

/// In-memory book. The store seals it with DPAPI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoiceBook {
    profiles: Vec<Profile>,
}

impl VoiceBook {
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    pub fn list(&self) -> Vec<VoiceprintInfo> {
        let mut rows: Vec<VoiceprintInfo> = self
            .profiles
            .iter()
            .map(|p| VoiceprintInfo {
                name: p.name.clone(),
                updated_at_ms: p.updated_at_ms,
                meeting_count: meeting_count(p),
            })
            .collect();
        rows.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then_with(|| a.name.cmp(&b.name)));
        rows
    }

    pub fn delete(&mut self, name: &str) -> bool {
        let name = normalize_name(name);
        let before = self.profiles.len();
        self.profiles.retain(|p| p.name != name);
        self.profiles.len() != before
    }

    pub fn clear(&mut self) {
        self.profiles.clear();
    }

    /// Renames a profile. When `to` already exists the samples are merged into it.
    pub fn rename(&mut self, from: &str, to: &str, now_ms: i64) -> Result<(), VoiceprintError> {
        let from = normalize_name(from);
        let to = normalize_name(to);
        if from.is_empty() || to.is_empty() {
            return Err(VoiceprintError::EmptyName);
        }
        if from == to {
            return Ok(());
        }
        let Some(index) = self.profiles.iter().position(|p| p.name == from) else {
            return Err(VoiceprintError::NotFound);
        };
        if self.profiles.iter().any(|p| p.name == to) {
            let moved = self.profiles.remove(index);
            let dest = self.profiles.iter_mut().find(|p| p.name == to).expect("just found");
            for sample in moved.samples {
                upsert_sample(dest, sample);
            }
            dest.updated_at_ms = now_ms;
            trim_samples(dest);
        } else {
            let profile = &mut self.profiles[index];
            profile.name = to;
            profile.updated_at_ms = now_ms;
        }
        Ok(())
    }

    /// Cosine of `embedding` against each profile centroid, highest first.
    pub fn scores(&self, embedding: &[f32]) -> Vec<(String, f32)> {
        let mut rows: Vec<(String, f32)> = self
            .profiles
            .iter()
            .filter_map(|p| {
                let score = score_samples(&p.samples, embedding);
                score.is_finite().then(|| (p.name.clone(), score))
            })
            .collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1));
        rows
    }
}

fn meeting_count(profile: &Profile) -> u32 {
    let mut seen = HashSet::new();
    for sample in &profile.samples {
        seen.insert(sample.meeting_id.as_str());
    }
    seen.len() as u32
}

fn upsert_sample(profile: &mut Profile, sample: Sample) {
    if let Some(existing) = profile
        .samples
        .iter_mut()
        .find(|s| s.meeting_id == sample.meeting_id && s.label == sample.label)
    {
        *existing = sample;
    } else {
        profile.samples.push(sample);
    }
    trim_samples(profile);
}

fn trim_samples(profile: &mut Profile) {
    if profile.samples.len() > MAX_SAMPLES {
        let drop = profile.samples.len() - MAX_SAMPLES;
        profile.samples.drain(0..drop);
    }
}

/// Records `embedding` under `new_name` when voiceprints are allowed for this meeting.
///
/// An empty `new_name` (the user restored the default label) leaves the book unchanged.
/// When `previous_name` is a different person, the sample stored for this meeting and label is
/// taken off that profile — a correction. A profile with no samples left is dropped, because the
/// voice moved; that is not the same as the user deleting someone.
///
/// Returns whether the book changed.
pub fn enroll_rename(
    book: &mut VoiceBook,
    remember: bool,
    speaker_labels: bool,
    meeting_type: &str,
    meeting_id: &str,
    label: &str,
    previous_name: Option<&str>,
    new_name: Option<&str>,
    embedding: &[f32],
    weight: u32,
    now_ms: i64,
) -> bool {
    if !voiceprints_allowed(remember, speaker_labels, meeting_type) {
        return false;
    }
    let Some(new_name) = new_name.map(normalize_name).filter(|n| !n.is_empty()) else {
        return false;
    };
    let Some(embedding) = normalized(embedding) else {
        return false;
    };
    let label = label.trim();
    if label.is_empty() || meeting_id.is_empty() {
        return false;
    }
    let previous = previous_name.map(normalize_name).filter(|n| !n.is_empty());
    let moved = previous.as_deref().is_some_and(|old| old != new_name);
    if moved {
        let old = previous.expect("moved means previous is set");
        if let Some(profile) = book.profiles.iter_mut().find(|p| p.name == old) {
            profile.samples.retain(|s| !(s.meeting_id == meeting_id && s.label == label));
        }
        book.profiles.retain(|p| !p.samples.is_empty());
    }
    if book.profiles.iter().all(|p| p.name != new_name) && book.profiles.len() >= MAX_PROFILES {
        return moved;
    }
    let sample = Sample {
        meeting_id: meeting_id.to_string(),
        label: label.to_string(),
        weight: weight.clamp(1, MAX_WEIGHT),
        embedding,
    };
    if let Some(profile) = book.profiles.iter_mut().find(|p| p.name == new_name) {
        upsert_sample(profile, sample);
        profile.updated_at_ms = now_ms;
    } else {
        book.profiles.push(Profile { name: new_name, updated_at_ms: now_ms, samples: vec![sample] });
    }
    true
}

/// An automatic name currently shown for a label, with the cosine that earned it.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoHit {
    pub name: String,
    pub score: f32,
}

/// A display-name change produced by recognition. `name: None` clears an automatic name.
#[derive(Clone, Debug, PartialEq)]
pub struct NameChange {
    pub label: String,
    pub name: Option<String>,
    pub score: f32,
}

/// Matches `focus` (and any label that loses its name to a better score) against the book.
///
/// `user_names` are labels the user typed; they are never overwritten and their names are reserved.
/// `suppressed` labels were restored to the default by the user and stay unnamed for this meeting.
/// The same name is never given to two labels: the higher cosine keeps it, ties stay with the
/// label that already has it.
pub fn plan_matches(
    book: &VoiceBook,
    focus: &str,
    centroids: &HashMap<String, Vec<f32>>,
    user_names: &HashMap<String, String>,
    auto: &HashMap<String, AutoHit>,
    suppressed: &HashSet<String>,
    threshold: f32,
) -> Vec<NameChange> {
    let mut auto = auto.clone();
    let mut queue = vec![focus.to_string()];
    let mut queued = HashSet::from([focus.to_string()]);
    let mut changes = Vec::new();
    while let Some(label) = queue.pop() {
        if suppressed.contains(&label) || user_names.contains_key(&label) {
            continue;
        }
        let Some(embedding) = centroids.get(&label) else { continue };
        let Some(hit) = best_available(book, embedding, &label, user_names, &auto, threshold) else {
            if auto.remove(&label).is_some() {
                changes.push(NameChange { label, name: None, score: 0.0 });
            }
            continue;
        };
        if let Some(other) = owner_of(&auto, &hit.name).filter(|other| other.as_str() != label) {
            let other = other.clone();
            auto.remove(&other);
            changes.push(NameChange { label: other.clone(), name: None, score: 0.0 });
            if queued.insert(other.clone()) {
                queue.push(other);
            }
        }
        auto.insert(label.clone(), AutoHit { name: hit.name.clone(), score: hit.score });
        changes.push(NameChange { label, name: Some(hit.name), score: hit.score });
    }
    changes
}

struct Hit {
    name: String,
    score: f32,
}

fn owner_of<'a>(auto: &'a HashMap<String, AutoHit>, name: &str) -> Option<&'a String> {
    auto.iter().find(|(_, hit)| hit.name == name).map(|(label, _)| label)
}

fn best_available(
    book: &VoiceBook,
    embedding: &[f32],
    label: &str,
    user_names: &HashMap<String, String>,
    auto: &HashMap<String, AutoHit>,
    threshold: f32,
) -> Option<Hit> {
    let taken_by_user: HashSet<&str> = user_names.values().map(String::as_str).collect();
    let mut best: Option<Hit> = None;
    for (name, score) in book.scores(embedding) {
        if score < threshold {
            break;
        }
        if taken_by_user.contains(name.as_str()) {
            continue;
        }
        if let Some(owner) = owner_of(auto, &name)
            && owner != label
            && auto[owner].score >= score
        {
            continue;
        }
        if best.as_ref().is_none_or(|hit| score > hit.score) {
            best = Some(Hit { name, score });
        }
    }
    best
}

fn score_samples(samples: &[Sample], query: &[f32]) -> f32 {
    if samples.is_empty() || query.is_empty() {
        return f32::NEG_INFINITY;
    }
    let dim = query.len();
    let mut sum = vec![0.0f32; dim];
    for sample in samples {
        if sample.embedding.len() != dim {
            return f32::NEG_INFINITY;
        }
        let w = sample.weight.max(1) as f32;
        for (acc, value) in sum.iter_mut().zip(&sample.embedding) {
            *acc += value * w;
        }
    }
    cosine(&sum, query)
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return f32::NEG_INFINITY;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (&x, &y) in a.iter().zip(b) {
        if !x.is_finite() || !y.is_finite() {
            return f32::NEG_INFINITY;
        }
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 { f32::NEG_INFINITY } else { dot / denom }
}

fn normalized(v: &[f32]) -> Option<Vec<f32>> {
    if v.is_empty() || v.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm.is_finite() && norm > 1e-12).then(|| v.iter().map(|x| x / norm).collect())
}

/// DPAPI-sealed book at `path`.
#[derive(Clone, Debug)]
pub struct VoiceprintStore {
    path: PathBuf,
}

impl VoiceprintStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn default_path() -> PathBuf {
        user_data_dir().join("voiceprints.bin")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing file → empty book. A decrypt or parse failure leaves the file in place.
    pub fn load(&self) -> Result<VoiceBook, VoiceprintError> {
        if !self.path.exists() {
            return Ok(VoiceBook::default());
        }
        let cipher = std::fs::read(&self.path)?;
        let plain = dpapi::unprotect(&cipher, ENTROPY).ok_or(VoiceprintError::Decrypt)?;
        book_from_bytes(&plain)
    }

    /// Writes the book, or deletes the file when it is empty.
    pub fn save(&self, book: &VoiceBook) -> Result<(), VoiceprintError> {
        if book.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
                Ok(()) => Ok(()),
            };
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let plain = book_to_bytes(book)?;
        let cipher = dpapi::protect(&plain, ENTROPY).ok_or(VoiceprintError::Encrypt)?;
        write_atomic(&self.path, &cipher)?;
        Ok(())
    }
}

fn book_to_bytes(book: &VoiceBook) -> Result<Vec<u8>, VoiceprintError> {
    let body = FileBody { version: FILE_VERSION, profiles: book.profiles.clone() };
    serde_json::to_vec(&body).map_err(|_| VoiceprintError::Parse)
}

fn book_from_bytes(bytes: &[u8]) -> Result<VoiceBook, VoiceprintError> {
    let body: FileBody = serde_json::from_slice(bytes).map_err(|_| VoiceprintError::Parse)?;
    if body.version != FILE_VERSION {
        return Err(VoiceprintError::Parse);
    }
    let mut profiles = Vec::new();
    for mut profile in body.profiles {
        profile.name = normalize_name(&profile.name);
        if profile.name.is_empty() {
            continue;
        }
        profile.samples.retain(|s| {
            !s.meeting_id.is_empty()
                && !s.label.is_empty()
                && s.embedding.iter().all(|x| x.is_finite())
                && !s.embedding.is_empty()
        });
        if profile.samples.is_empty() {
            continue;
        }
        profiles.push(profile);
    }
    Ok(VoiceBook { profiles })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(x: f32, y: f32) -> Vec<f32> {
        let n = (x * x + y * y).sqrt();
        vec![x / n, y / n]
    }

    fn enroll(book: &mut VoiceBook, name: &str, meeting: &str, label: &str, embedding: &[f32], weight: u32) {
        assert!(enroll_rename(
            book, true, true, "group", meeting, label, None, Some(name), embedding, weight, 1_000
        ));
    }

    #[test]
    fn voiceprints_stay_off_for_single_meetings_and_when_labels_are_off() {
        assert!(!voiceprints_allowed(false, true, "group"));
        assert!(!voiceprints_allowed(true, false, "group"));
        assert!(!voiceprints_allowed(true, true, "single"));
        assert!(!voiceprints_allowed(true, true, " Single "));
        assert!(voiceprints_allowed(true, true, "group"));
        assert!(voiceprints_allowed(true, true, "whatever"));
    }

    #[test]
    fn enroll_merges_corrections_and_a_cleared_name_keeps_the_profile() {
        let mut book = VoiceBook::default();
        assert!(!enroll_rename(
            &mut book, true, true, "single", "m1", "S1", None, Some("张三"), &[1.0, 0.0], 3, 10
        ));
        assert!(book.is_empty(), "single meetings never write a voiceprint");
        assert!(!enroll_rename(
            &mut book, true, true, "group", "m1", "S1", None, None, &[1.0, 0.0], 3, 10
        ));

        enroll(&mut book, "  张三  ", "m1", "S1", &[3.0, 0.0], 4);
        enroll(&mut book, "张三", "m2", "S2", &[1.0, 0.2], 2);
        assert_eq!(book.list()[0].meeting_count, 2);
        assert_eq!(book.list()[0].name, "张三");

        // Same meeting and label again: replace, don't double the meeting count.
        assert!(enroll_rename(
            &mut book, true, true, "group", "m1", "S1", Some("张三"), Some("张三"), &[1.0, 0.0], 9, 20
        ));
        assert_eq!(book.list()[0].meeting_count, 2);
        assert_eq!(book.profiles[0].samples.iter().find(|s| s.meeting_id == "m1").unwrap().weight, 9);

        // Restoring the default label does not delete the profile.
        let before = book.clone();
        assert!(!enroll_rename(
            &mut book, true, true, "group", "m1", "S1", Some("张三"), Some("   "), &[0.0, 1.0], 1, 30
        ));
        assert_eq!(book, before);

        // A correction moves this meeting's sample off 张三 and onto 李四.
        assert!(enroll_rename(
            &mut book, true, true, "group", "m1", "S1", Some("张三"), Some("李四"), &[0.0, 2.0], 5, 40
        ));
        let names: Vec<_> = book.list().into_iter().map(|p| p.name).collect();
        assert!(names.contains(&"张三".into()) && names.contains(&"李四".into()));
        let zhang = book.profiles.iter().find(|p| p.name == "张三").unwrap();
        assert!(zhang.samples.iter().all(|s| s.meeting_id != "m1"));
        assert_eq!(zhang.samples.len(), 1);
        let li = book.profiles.iter().find(|p| p.name == "李四").unwrap();
        assert_eq!(li.samples.len(), 1);
        assert_eq!(li.samples[0].label, "S1");

        // Moving the only remaining sample drops the empty profile.
        assert!(enroll_rename(
            &mut book, true, true, "group", "m2", "S2", Some("张三"), Some("李四"), &[0.0, 1.0], 1, 50
        ));
        assert!(book.profiles.iter().all(|p| p.name != "张三"));
        assert_eq!(book.profiles.iter().find(|p| p.name == "李四").unwrap().samples.len(), 2);
    }

    #[test]
    fn matching_respects_the_threshold_and_never_duplicates_a_name() {
        let mut book = VoiceBook::default();
        enroll(&mut book, "张三", "m", "S1", &[1.0, 0.0], 1);
        enroll(&mut book, "李四", "m", "S2", &[0.0, 1.0], 1);
        let threshold = RECOGNITION_THRESHOLD;

        let below = unit(0.74, 0.67);
        let user = HashMap::new();
        let auto = HashMap::new();
        let suppressed = HashSet::new();
        let centroids = HashMap::from([("S1".into(), below.clone())]);
        assert!(
            plan_matches(&book, "S1", &centroids, &user, &auto, &suppressed, threshold).is_empty(),
            "0.74 is under 0.75"
        );

        let on_bar = unit(0.75, 0.6614378);
        let centroids = HashMap::from([("S1".into(), on_bar.clone())]);
        let hit = plan_matches(&book, "S1", &centroids, &user, &auto, &suppressed, threshold);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].name.as_deref(), Some("张三"));
        assert!((hit[0].score - 0.75).abs() < 1e-3);

        // Closer to 李四 than to 张三.
        let centroids = HashMap::from([("S2".into(), unit(0.2, 0.98))]);
        let hit = plan_matches(&book, "S2", &centroids, &user, &auto, &suppressed, threshold);
        assert_eq!(hit[0].name.as_deref(), Some("李四"));

        // 张三 is the user's name for S1. S2 is clearly 李四, so that name is used.
        let user = HashMap::from([("S1".into(), "张三".into())]);
        let centroids = HashMap::from([("S2".into(), unit(0.2, 0.98))]);
        let hit = plan_matches(&book, "S2", &centroids, &user, &auto, &suppressed, threshold);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].label, "S2");
        assert_eq!(hit[0].name.as_deref(), Some("李四"));
        assert!(hit[0].score >= threshold);
        // S2 is closer to 张三, which is already taken, and 李四 is under the bar: no second name.
        let centroids = HashMap::from([("S2".into(), unit(0.98, 0.2))]);
        assert!(
            plan_matches(&book, "S2", &centroids, &user, &auto, &suppressed, threshold).is_empty(),
            "a taken name is not given out again"
        );

        // A user-owned label is not renamed, even when another profile scores higher.
        let centroids = HashMap::from([("S1".into(), unit(0.1, 0.99))]);
        assert!(plan_matches(&book, "S1", &centroids, &user, &auto, &suppressed, threshold).is_empty());

        let centroids = HashMap::from([("S3".into(), unit(0.99, 0.1))]);
        let suppressed = HashSet::from(["S3".into()]);
        assert!(plan_matches(&book, "S3", &centroids, &user, &auto, &suppressed, threshold).is_empty());
    }

    #[test]
    fn the_best_score_wins_when_two_labels_want_the_same_person() {
        let mut book = VoiceBook::default();
        enroll(&mut book, "张三", "m", "S1", &[1.0, 0.0], 1);
        enroll(&mut book, "李四", "m", "S2", &[0.0, 1.0], 1);
        let s1 = unit(0.80, 0.60); // cos 张三 = 0.80, 李四 = 0.60
        let s2 = unit(0.97, 0.24); // cos 张三 ≈ 0.97
        let auto = HashMap::from([(
            "S1".into(),
            AutoHit { name: "张三".into(), score: 0.80 },
        )]);
        let centroids = HashMap::from([("S1".into(), s1), ("S2".into(), s2)]);
        let changes = plan_matches(
            &book,
            "S2",
            &centroids,
            &HashMap::new(),
            &auto,
            &HashSet::new(),
            RECOGNITION_THRESHOLD,
        );
        let s2_name = changes.iter().find(|c| c.label == "S2").and_then(|c| c.name.clone());
        let s1_cleared = changes.iter().any(|c| c.label == "S1" && c.name.is_none());
        assert_eq!(s2_name.as_deref(), Some("张三"));
        assert!(s1_cleared, "S1's weaker automatic name is released: {changes:?}");
        // S1's cosine to 李四 is 0.60, under the bar, so it is not handed the other name.
        assert!(changes.iter().all(|c| c.label != "S1" || c.name.is_none()));
    }

    #[test]
    fn a_revoked_label_can_take_the_next_person() {
        let mut book = VoiceBook::default();
        // 李四 sits close to 张三, so one voice can clear 0.75 against both.
        // S1 prefers 张三 and still clears the bar for 李四. S2 is 张三 exactly and takes that name.
        let li = unit(0.92, 0.39);
        enroll(&mut book, "张三", "m", "S1", &[1.0, 0.0], 1);
        enroll(&mut book, "李四", "m", "S2", &li, 1);
        let s1 = unit(0.98, 0.16);
        let s2 = vec![1.0f32, 0.0];
        let s1_zhang = cosine(&[1.0, 0.0], &s1);
        let s1_li = cosine(&li, &s1);
        assert!(s1_zhang > s1_li && s1_li >= RECOGNITION_THRESHOLD && s1_zhang < 1.0);
        let auto = HashMap::from([("S1".into(), AutoHit { name: "张三".into(), score: s1_zhang })]);
        let centroids = HashMap::from([("S1".into(), s1), ("S2".into(), s2)]);
        let changes = plan_matches(
            &book,
            "S2",
            &centroids,
            &HashMap::new(),
            &auto,
            &HashSet::new(),
            RECOGNITION_THRESHOLD,
        );
        assert_eq!(
            changes.iter().find(|c| c.label == "S2").and_then(|c| c.name.as_deref()),
            Some("张三")
        );
        assert_eq!(
            changes.iter().rev().find(|c| c.label == "S1").and_then(|c| c.name.as_deref()),
            Some("李四"),
            "{changes:?}"
        );
    }

    #[test]
    fn rename_merges_delete_and_delete_all() {
        let mut book = VoiceBook::default();
        enroll(&mut book, "张三", "m1", "S1", &[1.0, 0.0], 1);
        enroll(&mut book, "李四", "m1", "S2", &[0.0, 1.0], 1);
        book.rename("张三", "李四", 9).unwrap();
        assert_eq!(book.list().len(), 1);
        assert_eq!(book.list()[0].name, "李四");
        assert_eq!(book.list()[0].meeting_count, 1);
        assert_eq!(book.profiles[0].samples.len(), 2);
        assert!(matches!(book.rename("没有", "王五", 1), Err(VoiceprintError::NotFound)));
        assert!(matches!(book.rename("李四", "  ", 1), Err(VoiceprintError::EmptyName)));

        assert!(book.delete("李四"));
        assert!(book.is_empty());
        assert!(!book.delete("李四"));
        enroll(&mut book, "王五", "m", "S1", &[1.0, 0.0], 1);
        book.clear();
        assert!(book.is_empty());
    }

    #[test]
    fn matching_a_small_book_stays_under_a_millisecond_scale() {
        let mut book = VoiceBook::default();
        for i in 0..32 {
            let mut embedding = vec![0.0f32; 192];
            embedding[i] = 1.0;
            let name = format!("P{i}");
            enroll(&mut book, &name, "m", "S1", &embedding, 1);
        }
        let mut query = vec![0.0f32; 192];
        query[3] = 1.0;
        let centroids = HashMap::from([("S9".into(), query)]);
        let started = std::time::Instant::now();
        for _ in 0..200 {
            let _ = plan_matches(
                &book,
                "S9",
                &centroids,
                &HashMap::new(),
                &HashMap::new(),
                &HashSet::new(),
                RECOGNITION_THRESHOLD,
            );
        }
        let elapsed = started.elapsed();
        assert!(elapsed.as_millis() < 500, "200 matches of 32×192 took {elapsed:?}");
    }

    #[test]
    fn json_rejects_a_future_version_and_drops_blank_profiles() {
        let ok = book_from_bytes(
            r#"{"version":1,"profiles":[{"name":" 张三 ","updatedAtMs":5,"samples":[{"meetingId":"m","label":"S1","weight":1,"embedding":[1.0,0.0]}]}]}"#
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(ok.list()[0].name, "张三");
        assert!(book_from_bytes(br#"{"version":2,"profiles":[]}"#).is_err());
        let dropped = book_from_bytes(br#"{"version":1,"profiles":[{"name":" ","updatedAtMs":1,"samples":[]}]}"#).unwrap();
        assert!(dropped.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn store_round_trips_under_dpapi_and_delete_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = VoiceprintStore::new(dir.path().join("voiceprints.bin"));
        assert!(store.load().unwrap().is_empty());
        let mut book = VoiceBook::default();
        enroll(&mut book, "张三", "meeting-voiceprint-marker", "S1", &[0.6, 0.8], 2);
        enroll(&mut book, "李四", "m2", "S2", &[0.0, 1.0], 1);
        store.save(&book).unwrap();
        let bytes = std::fs::read(store.path()).unwrap();
        assert!(!bytes.windows(6).any(|w| w == "张三".as_bytes()), "the name is not plaintext");
        assert!(!bytes.windows(12).any(|w| w == b"voiceprint-m"), "the meeting id is not plaintext");
        let loaded = store.load().unwrap();
        assert_eq!(loaded.list().len(), 2);
        let again = loaded.scores(&[0.6, 0.8]);
        assert_eq!(again[0].0, "张三");
        assert!(again[0].1 > 0.99);

        let mut loaded = loaded;
        assert!(loaded.delete("张三"));
        store.save(&loaded).unwrap();
        assert_eq!(store.load().unwrap().list().len(), 1);

        loaded.clear();
        store.save(&loaded).unwrap();
        assert!(!store.path().exists());
        assert!(store.load().unwrap().is_empty());
        store.save(&VoiceBook::default()).unwrap();
        assert!(!store.path().exists());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn saving_without_dpapi_does_not_write_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let store = VoiceprintStore::new(dir.path().join("voiceprints.bin"));
        let mut book = VoiceBook::default();
        enroll(&mut book, "张三", "m", "S1", &[1.0, 0.0], 1);
        assert!(matches!(store.save(&book), Err(VoiceprintError::Encrypt)));
        assert!(!store.path().exists());
    }
}
