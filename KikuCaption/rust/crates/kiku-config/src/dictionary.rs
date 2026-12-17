//! Per-user speech dictionaries (`dictionaries.json`): named prompt + hotword profiles per
//! recognition language, and one active profile per language. File shape matches the .NET
//! `SpeechDictionaryStore` (camelCase, schemaVersion 1).
//!
//! New installs pass an empty seed map, so the file starts with no profiles. A non-empty seed still
//! creates that language's read-only built-in (tests, and any caller that still supplies one).
//! Opening with empty seeds does not add, rewrite or delete profiles that are already on disk.

use crate::user::write_atomic;
use kiku_core::hotwords::{self, MAX_COUNT, MAX_TERM_LENGTH, MAX_TOTAL_CHARACTERS};
use kiku_core::time::{now_utc, parse_iso, to_iso, Instant};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

pub const SUPPORTED_LANGUAGES: [&str; 3] = ["ja", "zh", "en"];
pub const BUILT_IN_JA: Uuid = Uuid::from_u128(0xa1b2c3d4_0000_4000_8000_00000000000a);
pub const BUILT_IN_ZH: Uuid = Uuid::from_u128(0xa1b2c3d4_0000_4000_8000_00000000000b);
pub const BUILT_IN_EN: Uuid = Uuid::from_u128(0xa1b2c3d4_0000_4000_8000_00000000000c);
pub const MAX_NAME_LENGTH: usize = 60;
pub const MAX_INITIAL_PROMPT_LENGTH: usize = 2000;
const SCHEMA_VERSION: i32 = 1;

pub fn built_in_id(lang: &str) -> Option<Uuid> {
    match lang {
        "ja" => Some(BUILT_IN_JA),
        "zh" => Some(BUILT_IN_ZH),
        "en" => Some(BUILT_IN_EN),
        _ => None,
    }
}

pub fn is_supported_language(lang: &str) -> bool {
    SUPPORTED_LANGUAGES.contains(&lang)
}

fn built_in_name(lang: &str) -> &'static str {
    match lang {
        "ja" => "默认日语技术词典",
        "zh" => "默认中文技术词典",
        "en" => "默认英语技术词典",
        _ => "",
    }
}

/// Optional content for a built-in profile. The app no longer ships seeds; an empty value does not
/// create or overwrite a profile.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpeechContext {
    pub initial_prompt: Option<String>,
    pub hotwords: Vec<String>,
}

/// A known misrecognition kept as a hint: the captions may contain `heard` where `name` is meant.
/// Only the minutes and the translation read these; nothing rewrites the captions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Misheard {
    pub heard: String,
    pub name: String,
}

/// One row of the replacement rules older `dictionaries.json` files hold. Read once at load and
/// migrated into `hotwords` / `misheard` (see [`migrate_legacy_replacements`]); never written back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyReplacement {
    #[serde(default)]
    hotword: String,
    #[serde(default)]
    replacement: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DictionaryProfile {
    pub id: Uuid,
    pub name: String,
    pub language_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub hotwords: Vec<String>,
    /// Known misrecognitions (heard form → correct spelling) as hints for the minutes and the
    /// translation. They never change the captions.
    #[serde(default, deserialize_with = "null_as_default", skip_serializing_if = "Vec::is_empty")]
    pub misheard: Vec<Misheard>,
    /// The old replacement rules of a file written before they were removed. Migrated at load and
    /// never serialized again.
    #[serde(default, rename = "replacements", deserialize_with = "null_as_default", skip_serializing)]
    legacy_replacements: Vec<LegacyReplacement>,
    #[serde(default)]
    pub is_built_in: bool,
    #[serde(with = "iso", default = "epoch")]
    pub created_at: Instant,
    #[serde(with = "iso", default = "epoch")]
    pub updated_at: Instant,
}

impl DictionaryProfile {
    /// Validation shared by the UI and the store; returns the trimmed, bounded profile.
    pub fn normalized(&self) -> Result<Self, String> {
        let name = self.name.trim().to_string();
        let name_len = hotwords::utf16_len(&name);
        if name.is_empty() {
            return Err("词典名称不能为空。".into());
        }
        if name_len > MAX_NAME_LENGTH {
            return Err(format!("词典名称长度 {name_len} 超过上限 {MAX_NAME_LENGTH}。"));
        }
        if !is_supported_language(&self.language_code) {
            return Err(format!("不支持的识别语言：{}。", self.language_code));
        }
        let prompt = self.initial_prompt.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(str::to_string);
        if let Some(p) = &prompt {
            let len = hotwords::utf16_len(p);
            if len > MAX_INITIAL_PROMPT_LENGTH {
                return Err(format!("初始提示长度 {len} 超过上限 {MAX_INITIAL_PROMPT_LENGTH}。"));
            }
        }
        let terms = hotwords::normalize(&self.hotwords)?;
        let misheard = normalize_misheard(&self.misheard);
        Ok(Self { name, initial_prompt: prompt, hotwords: terms, misheard, legacy_replacements: Vec::new(), ..self.clone() })
    }
}

/// Trims the hints, drops the empty, multi-line and over-long ones and the duplicates, and keeps
/// them within the dictionary limits (`MAX_COUNT` entries, `MAX_TERM_LENGTH` each,
/// `MAX_TOTAL_CHARACTERS` in total). A hint is prompt material for the minutes and the
/// translation, so one over the limits is skipped, never an error.
fn normalize_misheard(misheard: &[Misheard]) -> Vec<Misheard> {
    let mut out: Vec<Misheard> = Vec::new();
    let mut total = 0usize;
    for m in misheard {
        let (heard, name) = (m.heard.trim(), m.name.trim());
        if heard.is_empty() || name.is_empty() || heard.contains(['\n', '\r']) || name.contains(['\n', '\r']) {
            continue;
        }
        let len = hotwords::utf16_len(heard) + hotwords::utf16_len(name);
        if hotwords::utf16_len(heard) > MAX_TERM_LENGTH || hotwords::utf16_len(name) > MAX_TERM_LENGTH {
            continue;
        }
        let key = (hotwords::fold_key(heard), hotwords::fold_key(name));
        if key.0 == key.1 || out.iter().any(|o| (hotwords::fold_key(&o.heard), hotwords::fold_key(&o.name)) == key) {
            continue;
        }
        if out.len() + 1 > MAX_COUNT || total + len > MAX_TOTAL_CHARACTERS {
            continue;
        }
        total += len;
        out.push(Misheard { heard: heard.to_string(), name: name.to_string() });
    }
    out
}

/// Turns the replacement rules of an older file into what the app uses now: every rule's
/// replacement becomes a hotword (the correct spelling), the rule's hotword (the katakana form) is
/// dropped as a hotword and kept as a hint for the minutes and the translation. A rule whose
/// hotword is the replacement in another case or width (`chatgpt` → `ChatGPT`) is a spelling fix,
/// not a misrecognition: the hotword takes the replacement's spelling in place (its score suffix
/// stays) and no hint is kept, so nothing points at a spelling the dictionary does not have. Such
/// a rule for a term the file does not list adds the spelling like any other rule.
///
/// Hotwords keep their file order, the new ones follow in rule order; duplicates are dropped by
/// folded key, and anything that would break the 64 / 40 / 1000 limits is skipped rather than
/// failing the load. The file itself is only rewritten the next time a dictionary is saved.
fn migrate_legacy_replacements(profile: &mut DictionaryProfile) {
    if profile.legacy_replacements.is_empty() {
        return;
    }
    let rows = std::mem::take(&mut profile.legacy_replacements);
    // What the file lists as hotwords, by folded key: a case-only rule respells one of these.
    let listed: HashSet<String> = profile.hotwords.iter().map(|t| hotwords::fold_key(hotwords::bare(t))).collect();
    let mut dropped: HashSet<String> = HashSet::new();
    let mut respelled: HashMap<String, String> = HashMap::new();
    let mut added: Vec<String> = Vec::new();
    for row in rows {
        let name = row.replacement.trim();
        if name.is_empty() {
            continue;
        }
        let heard = hotwords::bare(row.hotword.trim()).trim().to_string();
        let (heard_key, name_key) = (hotwords::fold_key(&heard), hotwords::fold_key(name));
        if heard_key == name_key {
            // The same term in another spelling: the hotword is respelled where it stands, and a
            // term the file does not list gets the replacement's spelling as a new hotword.
            if heard_key.is_empty() {
                continue;
            }
            if listed.contains(&heard_key) {
                respelled.entry(heard_key).or_insert_with(|| name.to_string());
            } else {
                added.push(name.to_string());
            }
            continue;
        }
        if !heard.is_empty() {
            dropped.insert(heard_key.clone());
        }
        added.push(name.to_string());
        let known = profile.misheard.iter().any(|m| hotwords::fold_key(&m.heard) == heard_key && hotwords::fold_key(&m.name) == name_key);
        if !heard.is_empty() && !known {
            profile.misheard.push(Misheard { heard, name: name.to_string() });
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total = 0usize;
    // The file's own hotwords keep their order (minus the katakana forms the rules replaced, and
    // with the case-only ones respelled), then the correct spellings follow in rule order.
    let mut push = |term: &str, drop_replaced: bool| {
        let term = term.trim();
        if term.is_empty() {
            return;
        }
        let key = hotwords::fold_key(hotwords::bare(term));
        if key.is_empty() || (drop_replaced && dropped.contains(&key)) || !seen.insert(key.clone()) {
            return;
        }
        // A case-only rule respells the term in place; its score suffix stays.
        let term = match respelled.get(&key) {
            Some(spelling) if drop_replaced => match hotwords::split_score(term).1 {
                Some(score) => format!("{spelling} :{score}"),
                None => spelling.clone(),
            },
            _ => term.to_string(),
        };
        let len = hotwords::utf16_len(&term);
        if out.len() + 1 > MAX_COUNT || len > MAX_TERM_LENGTH || total + len > MAX_TOTAL_CHARACTERS {
            return;
        }
        total += len;
        out.push(term);
    };
    for term in &profile.hotwords {
        push(term, true);
    }
    for term in &added {
        push(term, false);
    }
    profile.hotwords = out;
    profile.misheard = normalize_misheard(&profile.misheard);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileModel {
    #[serde(default)]
    schema_version: i32,
    #[serde(default, deserialize_with = "null_as_default")]
    active_by_language: BTreeMap<String, Uuid>,
    #[serde(default, deserialize_with = "null_as_default")]
    profiles: Vec<Option<DictionaryProfile>>,
}

impl Default for FileModel {
    fn default() -> Self {
        Self { schema_version: SCHEMA_VERSION, active_by_language: BTreeMap::new(), profiles: Vec::new() }
    }
}

struct State {
    active: BTreeMap<String, Uuid>,
    profiles: Vec<DictionaryProfile>,
}

pub struct DictionaryStore {
    path: PathBuf,
    seeds: BTreeMap<String, SpeechContext>,
    state: Mutex<State>,
}

impl DictionaryStore {
    pub fn open(directory: &Path, seeds: BTreeMap<String, SpeechContext>) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let path = directory.join("dictionaries.json");
        let (active, profiles) = load_or_recover(&path);
        let store = Self { path, seeds, state: Mutex::new(State { active, profiles }) };
        {
            let mut s = store.state.lock().unwrap();
            if store.ensure_built_ins_and_active(&mut s) {
                store.persist(&s)?;
            }
            tracing::info!(profiles = s.profiles.len(), "speech dictionary store ready");
        }
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn profiles(&self, language: Option<&str>) -> Vec<DictionaryProfile> {
        let s = self.state.lock().unwrap();
        s.profiles.iter().filter(|p| language.is_none_or(|l| p.language_code == l)).cloned().collect()
    }

    pub fn get(&self, id: Uuid) -> Option<DictionaryProfile> {
        self.state.lock().unwrap().profiles.iter().find(|p| p.id == id).cloned()
    }

    pub fn active_id(&self, language: &str) -> Uuid {
        self.resolve_active(&self.state.lock().unwrap(), language).id
    }

    pub fn active_profile(&self, language: &str) -> DictionaryProfile {
        self.resolve_active(&self.state.lock().unwrap(), language)
    }

    /// Creates (nil id) or updates a user profile.
    pub fn upsert(&self, profile: &DictionaryProfile) -> Result<DictionaryProfile, String> {
        let n = profile.normalized()?;
        let mut s = self.state.lock().unwrap();
        let existing = s.profiles.iter().position(|p| p.id == n.id && !n.id.is_nil());
        if existing.is_some_and(|i| s.profiles[i].is_built_in) {
            return Err("内置词典不可修改，请先复制为用户词典。".into());
        }
        let clash = s.profiles.iter().any(|p| {
            p.id != n.id && p.language_code == n.language_code && p.name.trim().to_lowercase() == n.name.to_lowercase()
        });
        if clash {
            return Err(format!("同一识别语言下已存在同名词典「{}」。", n.name));
        }
        let now = now_utc();
        let dto = DictionaryProfile {
            id: if n.id.is_nil() { Uuid::new_v4() } else { n.id },
            is_built_in: false,
            created_at: existing.map_or(now, |i| s.profiles[i].created_at),
            updated_at: now,
            ..n
        };
        match existing {
            Some(i) => s.profiles[i] = dto.clone(),
            None => s.profiles.push(dto.clone()),
        }
        self.persist(&s).map_err(|e| e.to_string())?;
        tracing::info!(id = %dto.id, lang = %dto.language_code, hotwords = dto.hotwords.len(), "speech dictionary saved");
        Ok(dto)
    }

    pub fn set_active(&self, language: &str, id: Uuid) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        let p = s.profiles.iter().find(|p| p.id == id).ok_or_else(|| format!("词典 {id} 不存在。"))?;
        if p.language_code != language {
            return Err(format!("词典 {id} 的语言（{}）与 {language} 不一致。", p.language_code));
        }
        s.active.insert(language.to_string(), id);
        self.persist(&s).map_err(|e| e.to_string())
    }

    pub fn delete(&self, id: Uuid) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        let i = s.profiles.iter().position(|p| p.id == id).ok_or_else(|| format!("词典 {id} 不存在。"))?;
        if s.profiles[i].is_built_in {
            return Err("内置词典不可删除。".into());
        }
        let removed = s.profiles.remove(i);
        if s.active.get(&removed.language_code) == Some(&id) {
            s.active.insert(removed.language_code.clone(), built_in_id(&removed.language_code).unwrap_or_default());
        }
        self.persist(&s).map_err(|e| e.to_string())
    }

    /// Re-seeds built-ins that have seed content. User profiles are untouched. With no seeds this
    /// is a no-op, so an existing built-in (and every user profile) stays as stored.
    pub fn restore_built_in_defaults(&self) -> std::io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let mut changed = false;
        for lang in SUPPORTED_LANGUAGES {
            if !self.seeds.get(lang).is_some_and(seed_has_content) {
                continue;
            }
            let mut seeded = self.build_built_in(lang, now_utc());
            match s.profiles.iter().position(|p| Some(p.id) == built_in_id(lang)) {
                Some(i) => {
                    seeded.created_at = s.profiles[i].created_at;
                    s.profiles[i] = seeded;
                }
                None => s.profiles.push(seeded),
            }
            changed = true;
        }
        if changed { self.persist(&s) } else { Ok(()) }
    }

    fn resolve_active(&self, s: &State, language: &str) -> DictionaryProfile {
        if let Some(p) = s.active.get(language).and_then(|id| s.profiles.iter().find(|p| p.id == *id)) {
            return p.clone();
        }
        if let Some(p) = built_in_id(language).and_then(|id| s.profiles.iter().find(|p| p.id == id)) {
            return p.clone();
        }
        self.build_built_in(if is_supported_language(language) { language } else { "ja" }, now_utc())
    }

    fn ensure_built_ins_and_active(&self, s: &mut State) -> bool {
        let mut changed = false;
        for lang in SUPPORTED_LANGUAGES {
            let id = built_in_id(lang).expect("supported");
            // Empty seeds must not invent a built-in, and must not delete profiles already stored.
            if self.seeds.get(lang).is_some_and(seed_has_content) && !s.profiles.iter().any(|p| p.id == id) {
                s.profiles.push(self.build_built_in(lang, now_utc()));
                changed = true;
            }
            let valid = s.active.get(lang).is_some_and(|a| s.profiles.iter().any(|p| p.id == *a));
            if !valid && s.profiles.iter().any(|p| p.id == id) {
                s.active.insert(lang.to_string(), id);
                changed = true;
            }
        }
        changed
    }

    fn build_built_in(&self, lang: &str, now: Instant) -> DictionaryProfile {
        let seed = self.seeds.get(lang).cloned().unwrap_or_default();
        DictionaryProfile {
            id: built_in_id(lang).expect("supported"),
            name: built_in_name(lang).to_string(),
            language_code: lang.to_string(),
            initial_prompt: seed.initial_prompt.filter(|p| !p.trim().is_empty()),
            hotwords: seed.hotwords,
            misheard: Vec::new(),
            legacy_replacements: Vec::new(),
            is_built_in: true,
            created_at: now,
            updated_at: now,
        }
    }

    fn persist(&self, s: &State) -> std::io::Result<()> {
        let model = FileModel {
            schema_version: SCHEMA_VERSION,
            active_by_language: s.active.clone(),
            profiles: s.profiles.iter().cloned().map(Some).collect(),
        };
        let json = serde_json::to_string_pretty(&model).map_err(std::io::Error::other)?;
        write_atomic(&self.path, json.as_bytes())
    }
}

fn load_or_recover(path: &Path) -> (BTreeMap<String, Uuid>, Vec<DictionaryProfile>) {
    let Ok(text) = std::fs::read_to_string(path) else { return Default::default() };
    match serde_json::from_str::<Option<FileModel>>(text.trim_start_matches('\u{feff}')) {
        Ok(Some(m)) => {
            // Drop structurally invalid rows so one bad entry cannot break startup.
            let profiles: Vec<DictionaryProfile> = m
                .profiles
                .into_iter()
                .flatten()
                .filter(|p| !p.id.is_nil() && !p.name.trim().is_empty() && !p.language_code.trim().is_empty())
                .map(|mut p| {
                    migrate_legacy_replacements(&mut p);
                    p
                })
                .collect();
            (m.active_by_language, profiles)
        }
        _ => {
            tracing::warn!("dictionaries.json is corrupt; backing up and restoring defaults");
            let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
            let mut backup = path.as_os_str().to_owned();
            backup.push(format!(".corrupt-{stamp}.bak"));
            let _ = std::fs::rename(path, PathBuf::from(backup));
            Default::default()
        }
    }
}

fn seed_has_content(seed: &SpeechContext) -> bool {
    seed.initial_prompt.as_deref().is_some_and(|p| !p.trim().is_empty()) || seed.hotwords.iter().any(|h| !h.trim().is_empty())
}

fn null_as_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn epoch() -> Instant {
    parse_iso("0001-01-01T00:00:00+00:00").expect("valid")
}

mod iso {
    use super::*;
    pub fn serialize<S: Serializer>(v: &Instant, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&to_iso(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Instant, D::Error> {
        let s = String::deserialize(d)?;
        parse_iso(&s).ok_or_else(|| serde::de::Error::custom(format!("bad timestamp {s:?}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeds() -> BTreeMap<String, SpeechContext> {
        BTreeMap::from([(
            "ja".to_string(),
            SpeechContext { initial_prompt: Some("会議".into()), hotwords: vec!["施策".into()] },
        )])
    }

    #[test]
    fn reads_dotnet_file_with_trimmed_fraction_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dictionaries.json"),
            r#"{
  "schemaVersion": 1,
  "activeByLanguage": { "ja": "5f0c6b1e-1111-4222-8333-444455556666", "zh": "a1b2c3d4-0000-4000-8000-00000000000b" },
  "profiles": [
    { "id": "5f0c6b1e-1111-4222-8333-444455556666", "name": "営業", "languageCode": "ja",
      "hotwords": ["見積"], "isBuiltIn": false,
      "createdAt": "2026-01-02T03:04:05.12+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" },
    null,
    { "id": "00000000-0000-0000-0000-000000000000", "name": "bad", "languageCode": "ja", "hotwords": null,
      "createdAt": "2026-01-02T03:04:05+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" }
  ]
}"#,
        )
        .unwrap();
        let store = DictionaryStore::open(dir.path(), seeds()).unwrap();
        let active = store.active_profile("ja");
        assert_eq!(active.name, "営業");
        assert_eq!(active.hotwords, vec!["見積"]);
        // Only the seeded language grows a built-in. The bad row is dropped. en/zh are not invented.
        assert_eq!(store.profiles(None).len(), 2);
        assert!(store.get(BUILT_IN_EN).is_none());
        assert_eq!(store.get(BUILT_IN_JA).unwrap().hotwords, vec!["施策"]);
    }

    #[test]
    fn empty_seeds_start_empty_and_keep_an_existing_dictionary() {
        let fresh = tempfile::tempdir().unwrap();
        let store = DictionaryStore::open(fresh.path(), BTreeMap::new()).unwrap();
        assert!(store.profiles(None).is_empty(), "a new dictionary has no built-in seed");
        assert!(!store.path().exists(), "nothing to write when there is no seed and no file");
        let spoken = store.active_profile("ja");
        assert!(spoken.initial_prompt.is_none() && spoken.hotwords.is_empty());
        assert!(!store.path().exists(), "reading the active profile must not create a built-in");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dictionaries.json");
        let original = r#"{
  "schemaVersion": 1,
  "activeByLanguage": { "ja": "5f0c6b1e-1111-4222-8333-444455556666" },
  "profiles": [
    { "id": "5f0c6b1e-1111-4222-8333-444455556666", "name": "営業", "languageCode": "ja",
      "initialPrompt": "ユーザー", "hotwords": ["見積"], "isBuiltIn": false,
      "createdAt": "2026-01-02T03:04:05+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" },
    { "id": "a1b2c3d4-0000-4000-8000-00000000000a", "name": "默认日语技术词典", "languageCode": "ja",
      "initialPrompt": "DMOの施策活用推進", "hotwords": ["施策", "DMO"], "isBuiltIn": true,
      "createdAt": "2026-01-02T03:04:05+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" }
  ]
}"#;
        std::fs::write(&path, original).unwrap();
        let kept = DictionaryStore::open(dir.path(), BTreeMap::new()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "empty seeds must not rewrite the file");
        assert_eq!(kept.profiles(None).len(), 2);
        assert_eq!(kept.active_profile("ja").name, "営業");
        let builtin = kept.get(BUILT_IN_JA).unwrap();
        assert_eq!(builtin.hotwords, vec!["施策".to_string(), "DMO".to_string()]);
        assert_eq!(builtin.initial_prompt.as_deref(), Some("DMOの施策活用推進"));
        kept.restore_built_in_defaults().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "restore with no seeds must not wipe stored profiles");
    }

    #[test]
    fn misheard_hints_round_trip_and_old_files_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = DictionaryStore::open(dir.path(), seeds()).unwrap();
        assert!(store.get(BUILT_IN_JA).unwrap().misheard.is_empty());
        let saved = store
            .upsert(&DictionaryProfile {
                id: Uuid::nil(),
                name: "AI".into(),
                language_code: "ja".into(),
                initial_prompt: None,
                hotwords: vec!["Gemini".into(), "Claude".into()],
                misheard: vec![
                    Misheard { heard: "ジェミニ".into(), name: "Gemini".into() },
                    Misheard { heard: "クロード".into(), name: "Claude".into() },
                    // Dropped: blank, the term itself, a duplicate and an over-long form.
                    Misheard { heard: " ".into(), name: "Gemini".into() },
                    Misheard { heard: "gemini".into(), name: "Gemini".into() },
                    Misheard { heard: "ジェミニ".into(), name: "Gemini".into() },
                    Misheard { heard: "x".repeat(41), name: "Gemini".into() },
                ],
                legacy_replacements: Vec::new(),
                is_built_in: false,
                created_at: now_utc(),
                updated_at: now_utc(),
            })
            .unwrap();
        assert_eq!(
            saved.misheard,
            vec![
                Misheard { heard: "ジェミニ".into(), name: "Gemini".into() },
                Misheard { heard: "クロード".into(), name: "Claude".into() }
            ]
        );
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"misheard\"") && text.contains("Gemini"));
        assert!(!text.contains("\"replacements\""), "the old key is never written again");
        let again = DictionaryStore::open(dir.path(), seeds()).unwrap();
        assert_eq!(again.get(saved.id).unwrap().misheard, saved.misheard);
        // The built-in profile has no hints, so the key is not written for it.
        assert_eq!(text.matches("\"misheard\"").count(), 1);
    }

    /// A file like the user's 「AI」 dictionary: hotwords plus ten replacement rules, one of which
    /// only fixes the case of a term the file lists (`chatgpt` → `ChatGPT`).
    const LEGACY_AI: &str = r#"{
  "schemaVersion": 1,
  "activeByLanguage": { "ja": "5f0c6b1e-1111-4222-8333-444455556666" },
  "profiles": [
    { "id": "5f0c6b1e-1111-4222-8333-444455556666", "name": "AI", "languageCode": "ja",
      "hotwords": ["ジェミニ", "クロード", "チャットGPT", "chatgpt", "K8s", "Kubernetes", "EKS", "施策"],
      "replacements": [
        { "hotword": "ジェミニ", "replacement": "Gemini" },
        { "hotword": "クロード", "replacement": "Claude" },
        { "hotword": "チャットGPT", "replacement": "ChatGPT" },
        { "hotword": "チャットジーピーティー", "replacement": "ChatGPT" },
        { "hotword": "chatgpt", "replacement": "ChatGPT" },
        { "hotword": "K8s", "replacement": "Kubernetes" },
        { "hotword": "Kube", "replacement": "Kubernetes" },
        { "hotword": "EKS", "replacement": "EKS" },
        { "hotword": "クロードコード", "replacement": "Claude Code" },
        { "hotword": "ノード", "replacement": "Node" }
      ],
      "isBuiltIn": false,
      "createdAt": "2026-01-02T03:04:05+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" }
  ]
}"#;

    #[test]
    fn old_replacement_rules_become_hotwords_and_hints_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dictionaries.json");
        std::fs::write(&path, LEGACY_AI).unwrap();
        let store = DictionaryStore::open(dir.path(), BTreeMap::new()).unwrap();
        let ai = store.active_profile("ja");
        // The katakana forms are gone; the correct spellings took their place after the terms the
        // file already had, in rule order, without duplicates. `chatgpt → ChatGPT` only fixes the
        // case of a term the file lists, so the term is respelled where it stands; `EKS → EKS`
        // rewrites a term to itself, so the term stays.
        assert_eq!(ai.hotwords, vec!["ChatGPT", "Kubernetes", "EKS", "施策", "Gemini", "Claude", "Claude Code", "Node"]);
        // The dropped forms are kept as hints for the minutes and the translation. `chatgpt` is
        // only the term in another case, so it is not a hint of its own.
        assert_eq!(
            ai.misheard,
            vec![
                Misheard { heard: "ジェミニ".into(), name: "Gemini".into() },
                Misheard { heard: "クロード".into(), name: "Claude".into() },
                Misheard { heard: "チャットGPT".into(), name: "ChatGPT".into() },
                Misheard { heard: "チャットジーピーティー".into(), name: "ChatGPT".into() },
                Misheard { heard: "K8s".into(), name: "Kubernetes".into() },
                Misheard { heard: "Kube".into(), name: "Kubernetes".into() },
                Misheard { heard: "クロードコード".into(), name: "Claude Code".into() },
                Misheard { heard: "ノード".into(), name: "Node".into() },
            ]
        );
        // Loading alone does not touch the user's file.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), LEGACY_AI);

        // Saving writes the new shape; the next load finds nothing left to migrate.
        let mut edited = ai.clone();
        edited.hotwords.push("Terraform".into());
        store.upsert(&edited).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"misheard\"") && !text.contains("\"replacements\""));
        let again = DictionaryStore::open(dir.path(), BTreeMap::new()).unwrap();
        let reloaded = again.active_profile("ja");
        assert_eq!(reloaded.hotwords, edited.hotwords);
        assert_eq!(reloaded.misheard, ai.misheard);
    }

    #[test]
    fn case_only_rules_respell_the_hotword_in_place_and_keep_its_score() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dictionaries.json"),
            r#"{ "schemaVersion": 1, "activeByLanguage": { "ja": "5f0c6b1e-1111-4222-8333-444455556666" },
  "profiles": [ { "id": "5f0c6b1e-1111-4222-8333-444455556666", "name": "AI", "languageCode": "ja",
      "hotwords": ["chatgpt :2.5", "ＥＫＳ", "eks"], "replacements": [
        { "hotword": "chatgpt", "replacement": "ChatGPT" },
        { "hotword": "eks", "replacement": "EKS" },
        { "hotword": "terraform", "replacement": "Terraform" }
      ], "isBuiltIn": false,
      "createdAt": "2026-01-02T03:04:05+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" } ] }"#,
        )
        .unwrap();
        let store = DictionaryStore::open(dir.path(), BTreeMap::new()).unwrap();
        let ai = store.active_profile("ja");
        // Each listed term keeps its place and its score, with the replacement's spelling; the
        // full-width and lower-case duplicates of EKS fold into the first one. A case-only rule for
        // a term the file does not list adds the spelling like any other rule.
        assert_eq!(ai.hotwords, vec!["ChatGPT :2.5", "EKS", "Terraform"]);
        assert!(ai.misheard.is_empty(), "a spelling fix is not a misrecognition");
    }

    #[test]
    fn migration_stays_inside_the_limits_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let hotwords: Vec<String> = (0..60).map(|i| format!("term{i:02}")).collect();
        let rules: Vec<String> = (0..20).map(|i| format!("{{ \"hotword\": \"かな{i:02}\", \"replacement\": \"Word{i:02}\" }}")).collect();
        let file = format!(
            r#"{{ "schemaVersion": 1, "activeByLanguage": {{ "ja": "5f0c6b1e-1111-4222-8333-444455556666" }},
  "profiles": [ {{ "id": "5f0c6b1e-1111-4222-8333-444455556666", "name": "Big", "languageCode": "ja",
      "hotwords": [{}], "replacements": [{}], "isBuiltIn": false,
      "createdAt": "2026-01-02T03:04:05+00:00", "updatedAt": "2026-01-02T03:04:05+00:00" }} ] }}"#,
            hotwords.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", "),
            rules.join(", ")
        );
        std::fs::write(dir.path().join("dictionaries.json"), file).unwrap();
        let store = DictionaryStore::open(dir.path(), BTreeMap::new()).unwrap();
        let big = store.active_profile("ja");
        assert_eq!(big.hotwords.len(), MAX_COUNT, "the table is filled, not failed");
        assert_eq!(&big.hotwords[..60], hotwords.as_slice(), "the file's own terms come first, in order");
        assert_eq!(&big.hotwords[60..], ["Word00", "Word01", "Word02", "Word03"], "the rest of the new spellings do not fit");
        assert_eq!(big.misheard.len(), 20, "the hints are kept even when their spellings do not fit");
    }

    #[test]
    fn built_ins_are_read_only_and_deleting_active_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = DictionaryStore::open(dir.path(), seeds()).unwrap();
        let mut b = store.get(BUILT_IN_JA).unwrap();
        b.name = "x".into();
        assert!(store.upsert(&b).is_err());
        assert!(store.delete(BUILT_IN_JA).is_err());

        let mine = store
            .upsert(&DictionaryProfile {
                id: Uuid::nil(),
                name: "  Mine ".into(),
                language_code: "ja".into(),
                initial_prompt: Some("  ".into()),
                hotwords: vec!["a".into(), "a".into()],
                misheard: Vec::new(),
                legacy_replacements: Vec::new(),
                is_built_in: true,
                created_at: now_utc(),
                updated_at: now_utc(),
            })
            .unwrap();
        assert_eq!((mine.name.as_str(), mine.initial_prompt.clone(), mine.hotwords.len(), mine.is_built_in), ("Mine", None, 1, false));
        let dup = DictionaryProfile { id: Uuid::nil(), name: "mine".into(), ..mine.clone() };
        assert!(store.upsert(&dup).unwrap_err().contains("同名"));
        assert!(store.set_active("zh", mine.id).is_err());
        store.set_active("ja", mine.id).unwrap();
        store.delete(mine.id).unwrap();
        assert_eq!(store.active_id("ja"), BUILT_IN_JA);

        // Reopen: state persisted.
        let again = DictionaryStore::open(dir.path(), seeds()).unwrap();
        assert_eq!(again.profiles(Some("ja")).len(), 1);
    }
}
