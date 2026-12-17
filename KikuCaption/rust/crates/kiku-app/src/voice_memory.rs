//! One meeting's link to the on-disk voiceprint book.
//!
//! Centroids stay in this process. They are written only when the user names a speaker, and only
//! for a group meeting with both speaker labels and "记住说话人声音" on. A single-presenter
//! meeting never loads the file. Recognition compares a centroid only after the clusterer says it
//! was created or moved; that work runs on a side task, not on the audio thread.

use kiku_config::{
    enroll_rename, plan_matches, voiceprints::normalize_name, voiceprints_allowed, AutoHit, VoiceBook, VoiceprintError,
    VoiceprintInfo, VoiceprintStore, RECOGNITION_THRESHOLD,
};
use kiku_core::id_n;
use kiku_speech::{ClusterNote, SpeakerNotify};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;
use uuid::Uuid;

struct Centroid {
    embedding: Vec<f32>,
    weight: u32,
}

pub struct MeetingVoices {
    pub session_id: Uuid,
    directory: PathBuf,
    active: bool,
    store: VoiceprintStore,
    book: Mutex<VoiceBook>,
    centroids: Mutex<HashMap<String, Centroid>>,
    autos: Mutex<HashMap<String, AutoHit>>,
    suppressed: Mutex<HashSet<String>>,
    /// Last profile this meeting enrolled for a label, so a rename after "restore default"
    /// still moves that sample. Restoring the default does not itself delete anything.
    enrolled: Mutex<HashMap<String, String>>,
    names: Mutex<()>,
}

impl MeetingVoices {
    pub fn open(
        session_id: Uuid,
        directory: PathBuf,
        remember: bool,
        speaker_labels: bool,
        meeting_type: &str,
        store: VoiceprintStore,
    ) -> Self {
        let wanted = voiceprints_allowed(remember, speaker_labels, meeting_type);
        let (book, active) = if wanted {
            match store.load() {
                Ok(book) => (book, true),
                Err(e) => {
                    tracing::warn!(error = %e, "voiceprints were not loaded; this meeting will not remember or match voices");
                    (VoiceBook::default(), false)
                }
            }
        } else {
            (VoiceBook::default(), false)
        };
        Self {
            session_id,
            directory,
            active,
            store,
            book: Mutex::new(book),
            centroids: Mutex::new(HashMap::new()),
            autos: Mutex::new(HashMap::new()),
            suppressed: Mutex::new(HashSet::new()),
            enrolled: Mutex::new(HashMap::new()),
            names: Mutex::new(()),
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// Channel of labels whose centroid was just created or moved. The closure only stores the
    /// centroid and sends the label; matching happens on the receiver.
    pub fn listener(self: &Arc<Self>) -> Option<(SpeakerNotify, mpsc::UnboundedReceiver<String>)> {
        if !self.active() {
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let hook = Arc::clone(self);
        let notify: SpeakerNotify = Arc::new(move |note: ClusterNote| {
            hook.remember_centroid(&note);
            if note.created || note.notable {
                let _ = tx.send(note.label);
            }
        });
        Some((notify, rx))
    }

    pub fn remember_centroid(&self, note: &ClusterNote) {
        if !self.active() {
            return;
        }
        lock(&self.centroids).insert(
            note.label.clone(),
            Centroid { embedding: note.centroid.clone(), weight: note.weight },
        );
    }

    /// Saves `speakers.json` and, when this meeting is allowed to, enrolls labels whose name changed.
    pub fn save_names_and_enroll(
        &self,
        names: &HashMap<String, String>,
    ) -> Result<HashMap<String, String>, String> {
        let _guard = lock(&self.names);
        let previous = kiku_storage::load_speaker_names(&self.directory);
        kiku_storage::save_speaker_names(&self.directory, names).map_err(|e| e.to_string())?;
        let saved = kiku_storage::load_speaker_names(&self.directory);
        if self.active() {
            self.enroll_locked(&previous, &saved);
        }
        Ok(saved)
    }

    /// Matches `label` against the book and writes any automatic names. Caller is the side task.
    pub fn on_cluster(&self, app: &AppHandle, label: &str) {
        if !self.active() {
            return;
        }
        let _guard = lock(&self.names);
        let changes = {
            let book = lock(&self.book);
            let centroids = lock(&self.centroids);
            let autos = lock(&self.autos).clone();
            let suppressed = lock(&self.suppressed).clone();
            let file_names = kiku_storage::load_speaker_names(&self.directory);
            let user = user_owned(&file_names, &autos);
            let owned: HashMap<String, Vec<f32>> =
                centroids.iter().map(|(k, c)| (k.clone(), c.embedding.clone())).collect();
            plan_matches(&book, label, &owned, &user, &autos, &suppressed, RECOGNITION_THRESHOLD)
        };
        if changes.is_empty() {
            return;
        }
        let suppressed = lock(&self.suppressed);
        let mut autos = lock(&self.autos);
        let mut file_names = kiku_storage::load_speaker_names(&self.directory);
        let mut dirty = false;
        for change in changes {
            if suppressed.contains(&change.label) {
                continue;
            }
            match change.name {
                Some(name) => {
                    let current = file_names.get(&change.label);
                    let owned_by_user = current.is_some() && autos.get(&change.label).map(|hit| &hit.name) != current;
                    if owned_by_user {
                        continue;
                    }
                    autos.insert(change.label.clone(), AutoHit { name: name.clone(), score: change.score });
                    if current != Some(&name) {
                        tracing::info!(label = %change.label, name = %name, score = change.score, "remembered speaker");
                        file_names.insert(change.label, name);
                        dirty = true;
                    }
                }
                None => {
                    if let Some(prev) = autos.remove(&change.label)
                        && file_names.get(&change.label) == Some(&prev.name)
                    {
                        file_names.remove(&change.label);
                        dirty = true;
                    }
                }
            }
        }
        if !dirty {
            return;
        }
        if let Err(e) = kiku_storage::save_speaker_names(&self.directory, &file_names) {
            tracing::warn!(error = %e, "automatic speaker name was not saved");
            return;
        }
        let _ = app.emit("speaker-names-changed", id_n(&self.session_id));
    }

    pub fn list(&self) -> Vec<VoiceprintInfo> {
        let _guard = lock(&self.names);
        lock(&self.book).list()
    }

    pub fn rename_person(&self, app: &AppHandle, from: &str, to: &str) -> Result<Vec<VoiceprintInfo>, VoiceprintError> {
        let _guard = lock(&self.names);
        let mut book = lock(&self.book);
        let snapshot = book.clone();
        book.rename(from, to, now_ms())?;
        if let Err(e) = self.store.save(&book) {
            *book = snapshot;
            return Err(e);
        }
        let from = normalize_name(from);
        let to = normalize_name(to);
        rewrite_name(&mut lock(&self.autos), &from, &to);
        rewrite_enrolled(&mut lock(&self.enrolled), &from, &to);
        if rewrite_file(&self.directory, &from, &to) {
            let _ = app.emit("speaker-names-changed", id_n(&self.session_id));
        }
        Ok(book.list())
    }

    pub fn delete_person(&self, app: &AppHandle, name: &str) -> Result<Vec<VoiceprintInfo>, VoiceprintError> {
        let _guard = lock(&self.names);
        let name = normalize_name(name);
        let mut book = lock(&self.book);
        let snapshot = book.clone();
        if !book.delete(&name) {
            return Ok(book.list());
        }
        if let Err(e) = self.store.save(&book) {
            *book = snapshot;
            return Err(e);
        }
        let mut autos = lock(&self.autos);
        if strip_auto_name(&self.directory, &mut autos, &name) {
            let _ = app.emit("speaker-names-changed", id_n(&self.session_id));
        }
        forget_name(&mut autos, &mut lock(&self.enrolled), &name);
        Ok(book.list())
    }

    pub fn delete_all(&self, app: &AppHandle) -> Result<(), VoiceprintError> {
        let _guard = lock(&self.names);
        let mut book = lock(&self.book);
        let snapshot = book.clone();
        book.clear();
        if let Err(e) = self.store.save(&book) {
            *book = snapshot;
            return Err(e);
        }
        // Names already typed in this meeting stay, and become manual so recognition
        // does not put a deleted person straight back.
        lock(&self.autos).clear();
        lock(&self.enrolled).clear();
        let _ = app;
        Ok(())
    }

    fn enroll_locked(&self, previous: &HashMap<String, String>, saved: &HashMap<String, String>) {
        let mut labels: Vec<&String> = previous.keys().chain(saved.keys()).collect();
        labels.sort();
        labels.dedup();
        let mut book = lock(&self.book);
        let centroids = lock(&self.centroids);
        let mut autos = lock(&self.autos);
        let mut suppressed = lock(&self.suppressed);
        let mut enrolled = lock(&self.enrolled);
        let mut changed = false;
        for label in labels {
            if !is_speaker_label(label) {
                continue;
            }
            let old = previous.get(label).map(String::as_str);
            let new = saved.get(label).map(String::as_str);
            if old == new {
                continue;
            }
            if new.is_none() {
                autos.remove(label);
                suppressed.insert(label.clone());
                continue;
            }
            suppressed.remove(label);
            autos.remove(label);
            let Some(centroid) = centroids.get(label) else { continue };
            let previous_name = old.or_else(|| enrolled.get(label).map(String::as_str));
            changed |= enroll_rename(
                &mut book,
                true,
                true,
                "group",
                &id_n(&self.session_id),
                label,
                previous_name,
                new,
                &centroid.embedding,
                centroid.weight,
                now_ms(),
            );
            if let Some(name) = new {
                enrolled.insert(label.clone(), name.to_string());
            }
        }
        drop(centroids);
        drop(autos);
        drop(suppressed);
        drop(enrolled);
        if changed && let Err(e) = self.store.save(&book) {
            tracing::warn!(error = %e, "voiceprint was not saved");
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

fn is_speaker_label(label: &str) -> bool {
    let mut chars = label.chars();
    matches!(chars.next(), Some('S'))
        && chars.next().is_some_and(|c| c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_digit())
}

fn user_owned(names: &HashMap<String, String>, autos: &HashMap<String, AutoHit>) -> HashMap<String, String> {
    names
        .iter()
        .filter(|(label, name)| autos.get(*label).map(|hit| &hit.name) != Some(*name))
        .map(|(label, name)| (label.clone(), name.clone()))
        .collect()
}

fn rewrite_name(autos: &mut HashMap<String, AutoHit>, from: &str, to: &str) {
    for hit in autos.values_mut() {
        if hit.name == from {
            hit.name = to.to_string();
        }
    }
}

fn rewrite_enrolled(enrolled: &mut HashMap<String, String>, from: &str, to: &str) {
    for name in enrolled.values_mut() {
        if name == from {
            *name = to.to_string();
        }
    }
}

fn rewrite_file(dir: &std::path::Path, from: &str, to: &str) -> bool {
    let mut names = kiku_storage::load_speaker_names(dir);
    let mut dirty = false;
    for name in names.values_mut() {
        if name == from {
            *name = to.to_string();
            dirty = true;
        }
    }
    if dirty {
        let _ = kiku_storage::save_speaker_names(dir, &names);
    }
    dirty
}

fn forget_name(autos: &mut HashMap<String, AutoHit>, enrolled: &mut HashMap<String, String>, name: &str) {
    autos.retain(|_, hit| hit.name != name);
    enrolled.retain(|_, enrolled_name| enrolled_name != name);
}

/// Drops a display name that recognition filled in. A name the user typed stays.
fn strip_auto_name(dir: &std::path::Path, autos: &mut HashMap<String, AutoHit>, name: &str) -> bool {
    let mut names = kiku_storage::load_speaker_names(dir);
    let mut dirty = false;
    names.retain(|label, current| {
        let automatic = autos.get(label).map(|hit| &hit.name) == Some(current) && current == name;
        if automatic {
            dirty = true;
        }
        !automatic
    });
    autos.retain(|_, hit| hit.name != name);
    if dirty {
        let _ = kiku_storage::save_speaker_names(dir, &names);
    }
    dirty
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn list(voices: Option<&MeetingVoices>) -> Result<Vec<VoiceprintInfo>, VoiceprintError> {
    if let Some(voices) = voices.filter(|v| v.active()) {
        return Ok(voices.list());
    }
    Ok(VoiceprintStore::new(VoiceprintStore::default_path()).load()?.list())
}

pub fn rename(
    voices: Option<&MeetingVoices>,
    app: &AppHandle,
    from: &str,
    to: &str,
) -> Result<Vec<VoiceprintInfo>, VoiceprintError> {
    if let Some(voices) = voices.filter(|v| v.active()) {
        return voices.rename_person(app, from, to);
    }
    edit_book(None, |book| book.rename(from, to, now_ms())).map(|(_, list)| list)
}

pub fn delete(voices: Option<&MeetingVoices>, app: &AppHandle, name: &str) -> Result<Vec<VoiceprintInfo>, VoiceprintError> {
    if let Some(voices) = voices.filter(|v| v.active()) {
        return voices.delete_person(app, name);
    }
    edit_book(None, |book| {
        book.delete(name);
        Ok(())
    })
    .map(|(_, list)| list)
}

pub fn delete_all(voices: Option<&MeetingVoices>, app: &AppHandle) -> Result<(), VoiceprintError> {
    if let Some(voices) = voices.filter(|v| v.active()) {
        return voices.delete_all(app);
    }
    edit_book(None, |book| {
        book.clear();
        Ok(())
    })
    .map(|_| ())
}

/// Edits the book the running meeting is using, or the file on disk when no meeting is remembering.
pub fn edit_book<T>(
    voices: Option<&MeetingVoices>,
    body: impl FnOnce(&mut VoiceBook) -> Result<T, VoiceprintError>,
) -> Result<(T, Vec<VoiceprintInfo>), VoiceprintError> {
    if let Some(voices) = voices.filter(|v| v.active()) {
        let _guard = lock(&voices.names);
        let mut book = lock(&voices.book);
        let snapshot = book.clone();
        let value = match body(&mut book) {
            Ok(value) => value,
            Err(e) => {
                *book = snapshot;
                return Err(e);
            }
        };
        if let Err(e) = voices.store.save(&book) {
            *book = snapshot;
            return Err(e);
        }
        return Ok((value, book.list()));
    }
    let store = VoiceprintStore::new(VoiceprintStore::default_path());
    let mut book = store.load()?;
    let value = body(&mut book)?;
    store.save(&book)?;
    Ok((value, book.list()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_speech::ClusterNote;

    fn note(label: &str, embedding: Vec<f32>) -> ClusterNote {
        ClusterNote { label: label.into(), centroid: embedding, weight: 2, created: true, notable: true }
    }

    fn names(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    #[test]
    fn a_single_meeting_never_touches_the_voiceprint_file() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = dir.path().join("meeting");
        std::fs::create_dir_all(&meeting).unwrap();
        let store_path = dir.path().join("voiceprints.bin");
        let voices = MeetingVoices::open(
            Uuid::nil(),
            meeting.clone(),
            true,
            true,
            "single",
            VoiceprintStore::new(&store_path),
        );
        assert!(!voices.active());
        voices.remember_centroid(&note("S1", vec![1.0, 0.0]));
        assert!(lock(&voices.centroids).is_empty());
        voices.save_names_and_enroll(&names(&[("S1", "张三")])).unwrap();
        assert!(!store_path.exists());
        assert_eq!(kiku_storage::load_speaker_names(&meeting).get("S1").map(String::as_str), Some("张三"));
    }

    #[test]
    fn labels_off_and_the_switch_off_are_also_excluded() {
        let dir = tempfile::tempdir().unwrap();
        for (remember, labels, kind) in [(true, false, "group"), (false, true, "group")] {
            let voices = MeetingVoices::open(
                Uuid::nil(),
                dir.path().to_path_buf(),
                remember,
                labels,
                kind,
                VoiceprintStore::new(dir.path().join("voiceprints.bin")),
            );
            assert!(!voices.active(), "{remember} {labels} {kind}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn naming_a_speaker_enrolls_and_restoring_the_default_keeps_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = dir.path().join("meeting");
        std::fs::create_dir_all(&meeting).unwrap();
        let store_path = dir.path().join("voiceprints.bin");
        let id = Uuid::new_v4();
        let voices = MeetingVoices::open(
            id,
            meeting.clone(),
            true,
            true,
            "group",
            VoiceprintStore::new(&store_path),
        );
        assert!(voices.active());
        voices.remember_centroid(&note("S1", vec![1.0, 0.0]));
        voices.save_names_and_enroll(&names(&[("S1", "张三")])).unwrap();
        let book = VoiceprintStore::new(&store_path).load().unwrap();
        assert_eq!(book.list()[0].name, "张三");
        assert_eq!(book.list()[0].meeting_count, 1);

        voices.save_names_and_enroll(&HashMap::new()).unwrap();
        assert_eq!(VoiceprintStore::new(&store_path).load().unwrap().list()[0].name, "张三");

        voices.remember_centroid(&note("S1", vec![0.0, 1.0]));
        voices.save_names_and_enroll(&names(&[("S1", "李四")])).unwrap();
        let book = VoiceprintStore::new(&store_path).load().unwrap();
        let names: Vec<_> = book.list().into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["李四".to_string()], "the corrected sample moved off 张三");
    }
}
