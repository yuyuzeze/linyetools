//! Per-user speech dictionaries (`dictionaries.json`): named prompt + hotword profiles per
//! recognition language, and one active profile per language. File shape matches the .NET
//! `SpeechDictionaryStore` (camelCase, schemaVersion 1).
//!
//! New installs pass an empty seed map, so the file starts with no profiles. A non-empty seed still
//! creates that language's read-only built-in (tests, and any caller that still supplies one).
//! Opening with empty seeds does not add, rewrite or delete profiles that are already on disk.

use crate::user::write_atomic;
use kiku_core::hotwords::{self, Replacement};
use kiku_core::time::{now_utc, parse_iso, to_iso, Instant};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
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
    /// Display forms of some hotwords (`ジェミニ` → `Gemini`), keyed by the hotword without its
    /// score suffix. Absent in older files; older builds ignore it.
    #[serde(default, deserialize_with = "null_as_default", skip_serializing_if = "Vec::is_empty")]
    pub replacements: Vec<Replacement>,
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
        let replacements = hotwords::normalize_replacements(&terms, &self.replacements)?;
        Ok(Self { name, initial_prompt: prompt, hotwords: terms, replacements, ..self.clone() })
    }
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
            replacements: Vec::new(),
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
            let profiles = m
                .profiles
                .into_iter()
                .flatten()
                .filter(|p| !p.id.is_nil() && !p.name.trim().is_empty() && !p.language_code.trim().is_empty())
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
    fn replacements_round_trip_and_old_files_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = DictionaryStore::open(dir.path(), seeds()).unwrap();
        assert!(store.get(BUILT_IN_JA).unwrap().replacements.is_empty());
        let saved = store
            .upsert(&DictionaryProfile {
                id: Uuid::nil(),
                name: "AI".into(),
                language_code: "ja".into(),
                initial_prompt: None,
                hotwords: vec!["ジェミニ :2.5".into(), "クロード".into()],
                replacements: vec![
                    Replacement { hotword: "ジェミニ :2.5".into(), replacement: "Gemini".into() },
                    Replacement { hotword: "クロード".into(), replacement: "".into() },
                ],
                is_built_in: false,
                created_at: now_utc(),
                updated_at: now_utc(),
            })
            .unwrap();
        assert_eq!(saved.replacements, vec![Replacement { hotword: "ジェミニ".into(), replacement: "Gemini".into() }]);
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"replacements\"") && text.contains("Gemini"));
        let again = DictionaryStore::open(dir.path(), seeds()).unwrap();
        assert_eq!(again.get(saved.id).unwrap().replacements, saved.replacements);
        // The built-in profile has no replacements, so the key is not written for it.
        assert_eq!(text.matches("\"replacements\"").count(), 1);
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
                replacements: Vec::new(),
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
