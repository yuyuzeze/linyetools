//! Cross-meeting search.
//!
//! Captions and translations are rows in `SearchDoc`, indexed by FTS5 with the trigram tokenizer.
//! Trigram matches a substring inside Chinese and Japanese, which the default unicode61 tokenizer
//! treats as one long token. The bundled SQLite in rusqlite is built with FTS5, and trigram has
//! shipped with SQLite since 3.34.
//!
//! Each character is folded before it is stored or queried: NFKC (fullwidth Latin, halfwidth
//! kana), Unicode lowercase, and whitespace mapped to a normal space. Matching is therefore
//! case- and width-insensitive. A needle shorter than 3 characters cannot use a trigram index, and
//! many Chinese words are two characters, so those queries use `LIKE` on the folded text.
//!
//! Minutes and speaker names live in files. The app copies them into `SearchDoc` when the file
//! mtime changes (`SearchSide`). Segment upserts, translation updates and session deletes keep the
//! caption and translation rows in sync. Schema v6 creates the tables and backfills segments.

use crate::StorageError;
use crate::repo::TranscriptStore;
use kiku_core::time::ticks_to_duration;
use kiku_core::{TranscriptSegment, TranscriptStatus, id_n};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

pub const KIND_CAPTION: &str = "caption";
pub const KIND_TRANSLATION: &str = "translation";
pub const KIND_MINUTES: &str = "minutes";
pub const KIND_SPEAKER: &str = "speaker";
/// Hits returned in one page. The next page is `offset + SEARCH_PAGE`.
pub const SEARCH_PAGE: i64 = 50;

pub(crate) const SEARCH_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS SearchDoc (
    Id        INTEGER PRIMARY KEY,
    SessionId TEXT NOT NULL,
    Kind      TEXT NOT NULL,
    SourceId  TEXT NOT NULL,
    Section   TEXT NOT NULL DEFAULT '',
    StartMs   INTEGER NOT NULL DEFAULT 0,
    Speaker   TEXT,
    Body      TEXT NOT NULL,
    Norm      TEXT NOT NULL,
    UNIQUE (SessionId, Kind, SourceId)
);
CREATE TABLE IF NOT EXISTS SearchSide (
    SessionId TEXT NOT NULL,
    Kind      TEXT NOT NULL,
    MtimeNs   INTEGER NOT NULL,
    PRIMARY KEY (SessionId, Kind)
);
CREATE VIRTUAL TABLE IF NOT EXISTS SearchFts USING fts5(
    Norm,
    content='SearchDoc',
    content_rowid='Id',
    tokenize = 'trigram case_sensitive 0'
);
CREATE TRIGGER IF NOT EXISTS SearchDoc_ai AFTER INSERT ON SearchDoc BEGIN
  INSERT INTO SearchFts(rowid, Norm) VALUES (new.Id, new.Norm);
END;
CREATE TRIGGER IF NOT EXISTS SearchDoc_ad AFTER DELETE ON SearchDoc BEGIN
  INSERT INTO SearchFts(SearchFts, rowid, Norm) VALUES ('delete', old.Id, old.Norm);
END;
CREATE TRIGGER IF NOT EXISTS SearchDoc_au AFTER UPDATE ON SearchDoc BEGIN
  INSERT INTO SearchFts(SearchFts, rowid, Norm) VALUES ('delete', old.Id, old.Norm);
  INSERT INTO SearchFts(rowid, Norm) VALUES (new.Id, new.Norm);
END;
"#;

const FTS_SQL: &str = r#"
SELECT d.SessionId, d.Kind, d.SourceId, d.Section, d.StartMs, d.Speaker, d.Body, m.StartedAt
FROM (
    SELECT rowid AS DocId, rank AS Score
    FROM SearchFts
    WHERE SearchFts MATCH ?1
    ORDER BY rank, rowid
    LIMIT ?2 OFFSET ?3
) f
JOIN SearchDoc d ON d.Id = f.DocId
JOIN MeetingSession m ON m.Id = d.SessionId
ORDER BY f.Score, f.DocId
"#;

const LIKE_SQL: &str = r#"
SELECT d.SessionId, d.Kind, d.SourceId, d.Section, d.StartMs, d.Speaker, d.Body, m.StartedAt
FROM SearchDoc d
JOIN MeetingSession m ON m.Id = d.SessionId
WHERE d.Norm LIKE ?1 ESCAPE '\'
ORDER BY m.StartedAt DESC, d.StartMs ASC, d.Id ASC
LIMIT ?2 OFFSET ?3
"#;

type Result<T> = std::result::Result<T, StorageError>;

/// One searchable piece of a meeting that is not a caption row (a minutes field or a speaker name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideDoc {
    pub source_id: String,
    pub section: String,
    pub start_ms: u64,
    pub speaker: Option<String>,
    pub body: String,
}

/// A meeting the search index may refresh from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSessionRef {
    pub id: Uuid,
    pub directory: String,
}

/// One hit. `before` / `matched` / `after` are a window of the original text; `matched` is the
/// original spelling of the needle (so a search for `hello` can highlight `Hello`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub session_id: String,
    pub started_at: String,
    pub meeting_title: String,
    pub kind: String,
    pub section: String,
    pub source_id: String,
    pub start_ms: u64,
    pub speaker: Option<String>,
    pub speaker_name: Option<String>,
    pub before: String,
    pub matched: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub has_more: bool,
}

struct RawHit {
    session_id: String,
    kind: String,
    source_id: String,
    section: String,
    start_ms: u64,
    speaker: Option<String>,
    body: String,
    started_at: String,
}

impl TranscriptStore {
    /// Meetings the caller can stat for `minutes.json` and `speakers.json`.
    pub fn search_sessions(&self) -> Result<Vec<SearchSessionRef>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT Id, OutputDirectory FROM MeetingSession")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                let (id, directory) = row?;
                let id = Uuid::parse_str(&id)
                    .map_err(|_| StorageError::corrupt(format!("bad id {id:?}")))?;
                out.push(SearchSessionRef { id, directory });
            }
            Ok(out)
        })
    }

    /// File mtime last copied into the index, or `None` when this side has never been indexed.
    pub fn side_mtime(&self, session_id: Uuid, kind: &str) -> Result<Option<i64>> {
        let key = id_n(&session_id);
        self.with(|c| {
            Ok(c.query_row(
                "SELECT MtimeNs FROM SearchSide WHERE SessionId=?1 AND Kind=?2",
                params![key, kind],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// Replaces every document of `kind` (`minutes` or `speaker`) for one meeting.
    pub fn set_side_docs(
        &self,
        session_id: Uuid,
        kind: &str,
        mtime_ns: i64,
        docs: &[SideDoc],
    ) -> Result<()> {
        if kind != KIND_MINUTES && kind != KIND_SPEAKER {
            return Err(StorageError::msg(
                "bad_search_kind",
                "内部错误：未知的搜索文档类型。",
            ));
        }
        let key = id_n(&session_id);
        self.with(|c| {
            let tx = c.transaction()?;
            let exists: Option<i64> = tx
                .query_row("SELECT 1 FROM MeetingSession WHERE Id=?1", [&key], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Ok(());
            }
            tx.execute(
                "DELETE FROM SearchDoc WHERE SessionId=?1 AND Kind=?2",
                params![key, kind],
            )?;
            for doc in docs {
                let speaker = doc.speaker.as_deref().filter(|s| !s.trim().is_empty());
                insert_doc(
                    &tx,
                    &key,
                    kind,
                    &doc.source_id,
                    &doc.section,
                    doc.start_ms,
                    speaker,
                    &doc.body,
                )?;
            }
            tx.execute(
                "INSERT INTO SearchSide (SessionId, Kind, MtimeNs) VALUES (?1, ?2, ?3)
                 ON CONFLICT(SessionId, Kind) DO UPDATE SET MtimeNs = excluded.MtimeNs",
                params![key, kind, mtime_ns],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Top [`SEARCH_PAGE`] hits. An empty or whitespace query returns no hits.
    pub fn search(&self, query: &str, offset: i64) -> Result<SearchPage> {
        let norm = query_norm(query);
        if norm.is_empty() {
            return Ok(SearchPage {
                hits: Vec::new(),
                has_more: false,
            });
        }
        let offset = offset.max(0);
        let fts = norm.chars().count() >= 3;
        let started = std::time::Instant::now();
        let page = self.with(|c| {
            let fetch = SEARCH_PAGE + 1;
            let mut raw = if fts {
                let match_q = fts_match_query(&norm);
                query_hits(c, FTS_SQL, params![match_q, fetch, offset])?
            } else {
                query_hits(c, LIKE_SQL, params![like_pattern(&norm), fetch, offset])?
            };
            let has_more = raw.len() > SEARCH_PAGE as usize;
            if has_more {
                raw.truncate(SEARCH_PAGE as usize);
            }
            Ok(SearchPage {
                hits: attach(c, raw, &norm)?,
                has_more,
            })
        })?;
        tracing::debug!(
            engine = if fts { "fts" } else { "like" },
            hits = page.hits.len(),
            ms = started.elapsed().as_millis() as u64,
            "meeting search"
        );
        Ok(page)
    }
}

pub(crate) fn index_segment(conn: &Connection, s: &TranscriptSegment) -> Result<()> {
    let speaker = s.speaker.clone().filter(|label| !label.trim().is_empty());
    write_index(
        conn,
        &id_n(&s.session_id),
        &id_n(&s.id),
        s.start.as_millis() as u64,
        speaker.as_deref(),
        &s.text,
        s.translation.as_deref(),
        s.status != TranscriptStatus::Partial,
    )
}

pub(crate) fn reindex_segment(conn: &Connection, id: Uuid) -> Result<()> {
    let key = id_n(&id);
    let row = conn
        .query_row(
            "SELECT SessionId, StartTicks, Text, Translation, Status, Speaker FROM TranscriptSegment WHERE Id=?1",
            [&key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((session_id, ticks, text, translation, status, speaker)) = row else {
        return Ok(());
    };
    let speaker = speaker.filter(|label| !label.trim().is_empty());
    write_index(
        conn,
        &session_id,
        &key,
        ticks_to_duration(ticks).as_millis() as u64,
        speaker.as_deref(),
        &text,
        translation.as_deref(),
        status != "Partial",
    )
}

pub(crate) fn backfill_search(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT Id, SessionId, StartTicks, Text, Translation, Status, Speaker FROM TranscriptSegment",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut pending = Vec::new();
    for row in rows {
        pending.push(row?);
    }
    drop(stmt);
    for (source_id, session_id, ticks, text, translation, status, speaker) in pending {
        let speaker = speaker.filter(|label| !label.trim().is_empty());
        write_index(
            conn,
            &session_id,
            &source_id,
            ticks_to_duration(ticks).as_millis() as u64,
            speaker.as_deref(),
            &text,
            translation.as_deref(),
            status != "Partial",
        )?;
    }
    Ok(())
}

fn write_index(
    conn: &Connection,
    session_id: &str,
    source_id: &str,
    start_ms: u64,
    speaker: Option<&str>,
    text: &str,
    translation: Option<&str>,
    indexable: bool,
) -> Result<()> {
    let sql = format!(
        "DELETE FROM SearchDoc WHERE SessionId=?1 AND SourceId=?2 AND Kind IN ('{KIND_CAPTION}','{KIND_TRANSLATION}')"
    );
    conn.execute(&sql, params![session_id, source_id])?;
    if !indexable {
        return Ok(());
    }
    insert_doc(
        conn,
        session_id,
        KIND_CAPTION,
        source_id,
        "",
        start_ms,
        speaker,
        text,
    )?;
    if let Some(translation) = translation {
        insert_doc(
            conn,
            session_id,
            KIND_TRANSLATION,
            source_id,
            "",
            start_ms,
            speaker,
            translation,
        )?;
    }
    Ok(())
}

fn insert_doc(
    conn: &Connection,
    session_id: &str,
    kind: &str,
    source_id: &str,
    section: &str,
    start_ms: u64,
    speaker: Option<&str>,
    body: &str,
) -> Result<()> {
    let norm = normalize(body);
    if norm.trim().is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO SearchDoc (SessionId, Kind, SourceId, Section, StartMs, Speaker, Body, Norm)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            session_id,
            kind,
            source_id,
            section,
            start_ms as i64,
            speaker,
            body,
            norm
        ],
    )?;
    Ok(())
}

fn query_hits(conn: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<RawHit>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(args, read_raw)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn read_raw(r: &Row) -> rusqlite::Result<RawHit> {
    let ms: i64 = r.get(4)?;
    let speaker: Option<String> = r.get(5)?;
    Ok(RawHit {
        session_id: r.get(0)?,
        kind: r.get(1)?,
        source_id: r.get(2)?,
        section: r.get(3)?,
        start_ms: ms.max(0) as u64,
        speaker: speaker.filter(|s| !s.trim().is_empty()),
        body: r.get(6)?,
        started_at: r.get(7)?,
    })
}

fn attach(conn: &Connection, raws: Vec<RawHit>, query_norm: &str) -> Result<Vec<SearchHit>> {
    let mut sessions: Vec<String> = raws.iter().map(|r| r.session_id.clone()).collect();
    sessions.sort();
    sessions.dedup();
    let (titles, names) = labels(conn, &sessions)?;
    let mut hits = Vec::with_capacity(raws.len());
    for raw in raws {
        let (before, matched, after) = snippet(&raw.body, query_norm);
        let speaker_name = raw
            .speaker
            .as_ref()
            .and_then(|label| names.get(&(raw.session_id.clone(), label.clone())).cloned());
        hits.push(SearchHit {
            meeting_title: titles.get(&raw.session_id).cloned().unwrap_or_default(),
            speaker_name,
            before,
            matched,
            after,
            session_id: raw.session_id,
            started_at: raw.started_at,
            kind: raw.kind,
            section: raw.section,
            source_id: raw.source_id,
            start_ms: raw.start_ms,
            speaker: raw.speaker,
        });
    }
    Ok(hits)
}

fn labels(
    conn: &Connection,
    sessions: &[String],
) -> Result<(HashMap<String, String>, HashMap<(String, String), String>)> {
    let mut titles = HashMap::new();
    let mut names = HashMap::new();
    if sessions.is_empty() {
        return Ok((titles, names));
    }
    let mut marks = String::new();
    for i in 0..sessions.len() {
        if i > 0 {
            marks.push(',');
        }
        marks.push('?');
    }
    let sql = format!(
        "SELECT SessionId, Kind, SourceId, Body FROM SearchDoc
         WHERE SessionId IN ({marks})
           AND ((Kind = '{KIND_MINUTES}' AND SourceId = 'title') OR Kind = '{KIND_SPEAKER}')"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(sessions.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (session, kind, source, body) = row?;
        if kind == KIND_MINUTES {
            titles.insert(session, body);
        } else if kind == KIND_SPEAKER {
            names.insert((session, source), body);
        }
    }
    Ok((titles, names))
}

fn query_norm(query: &str) -> String {
    normalize(query).trim().to_string()
}

fn fts_match_query(norm: &str) -> String {
    let mut q = String::from('"');
    for c in norm.chars() {
        if c == '"' {
            q.push('"');
        }
        q.push(c);
    }
    q.push('"');
    q
}

fn like_pattern(norm: &str) -> String {
    let mut p = String::with_capacity(norm.len() + 2);
    p.push('%');
    for c in norm.chars() {
        if matches!(c, '\\' | '%' | '_') {
            p.push('\\');
        }
        p.push(c);
    }
    p.push('%');
    p
}

/// Fold one character. Zero-width characters disappear; other whitespace becomes a normal space.
fn fold_chars(ch: char) -> String {
    if matches!(ch, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}') {
        return String::new();
    }
    let mut out = String::new();
    for c in ch.to_string().nfkc() {
        for lower in c.to_lowercase() {
            out.push(if lower.is_whitespace() { ' ' } else { lower });
        }
    }
    out
}

fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push_str(&fold_chars(ch));
    }
    out
}

fn normalize_mapped(s: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(s.len());
    let mut map = Vec::new();
    for (i, ch) in s.chars().enumerate() {
        let piece = fold_chars(ch);
        for _ in piece.chars() {
            map.push(i);
        }
        out.push_str(&piece);
    }
    (out, map)
}

fn snippet(body: &str, query_norm: &str) -> (String, String, String) {
    let (norm, map) = normalize_mapped(body);
    let Some(byte) = (!query_norm.is_empty())
        .then(|| norm.find(query_norm))
        .flatten()
    else {
        return (window(body), String::new(), String::new());
    };
    let start_n = norm[..byte].chars().count();
    let qn = query_norm.chars().count();
    if qn == 0 || start_n + qn > map.len() {
        return (window(body), String::new(), String::new());
    }
    let orig_start = map[start_n];
    let orig_end = map[start_n + qn - 1] + 1;
    let chars: Vec<char> = body.chars().collect();
    if orig_end > chars.len() {
        return (window(body), String::new(), String::new());
    }
    let from = orig_start.saturating_sub(36);
    let to = (orig_end + 80).min(chars.len());
    let mut before: String = chars[from..orig_start].iter().collect();
    let matched: String = chars[orig_start..orig_end].iter().collect();
    let mut after: String = chars[orig_end..to].iter().collect();
    if from > 0 {
        before.insert(0, '…');
    }
    if to < chars.len() {
        after.push('…');
    }
    (flatten(before), flatten(matched), flatten(after))
}

fn window(body: &str) -> String {
    let mut text: String = body.chars().take(80).collect();
    if body.chars().nth(80).is_some() {
        text.push('…');
    }
    flatten(text)
}

fn flatten(s: String) -> String {
    s.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_core::time::now_local;
    use kiku_core::*;
    use std::collections::HashSet;
    use std::path::Path;
    use std::time::Duration;

    fn setup() -> (tempfile::TempDir, TranscriptStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TranscriptStore::new(dir.path().join("db.sqlite"));
        (dir, store)
    }

    fn session(dir: &Path) -> MeetingSession {
        let id = Uuid::new_v4();
        MeetingSession {
            id,
            started_at: now_local(),
            ended_at: None,
            recognition_language: "ja".into(),
            output_directory: dir.join(id_n(&id)).display().to_string(),
            recording_path: None,
            translation_enabled: None,
            translation_source: None,
            translation_target: None,
            translation_model: None,
        }
    }

    fn final_seg(session_id: Uuid, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: Uuid::new_v4(),
            session_id,
            start: Duration::from_secs(75),
            end: Duration::from_secs(80),
            language: "zh".into(),
            text: text.into(),
            translation: None,
            status: TranscriptStatus::Final,
            confidence: Some(0.9),
            speaker: None,
            created_at: now_local(),
        }
    }

    fn hits(store: &TranscriptStore, q: &str) -> Vec<SearchHit> {
        store.search(q, 0).unwrap().hits
    }

    #[test]
    fn cjk_mixed_case_and_width_match_and_keep_the_original_spelling() {
        let (dir, store) = setup();
        let s = session(dir.path());
        store.create_session(&s).unwrap();
        let mut seg = final_seg(s.id, "Say Hello ＡＢＣ，下个季度的预算还要再确认");
        seg.speaker = Some("S1".into());
        seg.start = Duration::from_millis(12_500);
        store.upsert_segment(&seg).unwrap();
        store
            .set_side_docs(
                s.id,
                KIND_SPEAKER,
                1,
                &[SideDoc {
                    source_id: "S1".into(),
                    section: "name".into(),
                    start_ms: 0,
                    speaker: Some("S1".into()),
                    body: "田中".into(),
                }],
            )
            .unwrap();

        let hello = hits(&store, "HELLO");
        assert_eq!(hello.len(), 1);
        assert_eq!(hello[0].matched, "Hello");
        assert_eq!(hello[0].kind, KIND_CAPTION);
        assert_eq!(hello[0].start_ms, 12_500);
        assert_eq!(hello[0].speaker_name.as_deref(), Some("田中"));

        assert_eq!(hits(&store, "abc")[0].matched, "ＡＢＣ");
        assert_eq!(hits(&store, "ａｂｃ")[0].matched, "ＡＢＣ");
        // Two characters: LIKE, not the trigram index.
        assert_eq!(hits(&store, "预算")[0].matched, "预算");
        // One character, and a 3-character trigram query, on the same line.
        assert_eq!(hits(&store, "确").len(), 1);
        assert_eq!(hits(&store, "季度的")[0].source_id, id_n(&seg.id));

        let name = hits(&store, "田中");
        assert_eq!(name.len(), 1);
        assert_eq!(name[0].kind, KIND_SPEAKER);
    }

    #[test]
    fn japanese_substring_halfwidth_kana_and_translation_updates() {
        let (dir, store) = setup();
        let s = session(dir.path());
        store.create_session(&s).unwrap();
        let seg = final_seg(s.id, "来週の打ち合わせでメールを確認します");
        store.upsert_segment(&seg).unwrap();
        store.upsert_segment(&seg).unwrap();
        assert_eq!(
            hits(&store, "打ち合わせ").len(),
            1,
            "a second upsert must not duplicate the hit"
        );
        assert_eq!(hits(&store, "ﾒｰﾙ")[0].matched, "メール");

        store
            .set_segment_translation(seg.id, Some("Budget plan"), TranscriptStatus::Translated)
            .unwrap();
        let translated = hits(&store, "budget");
        assert_eq!(translated.len(), 1);
        assert_eq!(translated[0].kind, KIND_TRANSLATION);
        assert_eq!(translated[0].matched, "Budget");
        store
            .set_segment_translation(seg.id, None, TranscriptStatus::TranslationFailed)
            .unwrap();
        assert!(hits(&store, "budget").is_empty());
        assert_eq!(hits(&store, "打ち合わせ").len(), 1);
    }

    #[test]
    fn editing_text_drops_the_old_hit_and_partials_are_skipped() {
        let (dir, store) = setup();
        let s = session(dir.path());
        store.create_session(&s).unwrap();
        let mut seg = final_seg(s.id, "预算会议");
        store.upsert_segment(&seg).unwrap();
        assert_eq!(hits(&store, "预算").len(), 1);
        seg.text = "日程安排".into();
        store.upsert_segment(&seg).unwrap();
        assert!(hits(&store, "预算").is_empty());
        assert_eq!(hits(&store, "日程").len(), 1);

        let mut partial = final_seg(s.id, "临时字幕不会被搜到");
        partial.status = TranscriptStatus::Partial;
        store.upsert_segment(&partial).unwrap();
        assert!(hits(&store, "临时字幕").is_empty());
        assert!(hits(&store, "   ").is_empty());
    }

    #[test]
    fn deleted_meetings_and_their_minutes_are_excluded() {
        let (dir, store) = setup();
        let kept = session(dir.path());
        let gone = session(dir.path());
        store.create_session(&kept).unwrap();
        store.create_session(&gone).unwrap();
        store
            .upsert_segment(&final_seg(kept.id, "只在留下的会议"))
            .unwrap();
        store
            .upsert_segment(&final_seg(gone.id, "只在删除的会议"))
            .unwrap();
        store
            .set_side_docs(
                gone.id,
                KIND_MINUTES,
                1,
                &[SideDoc {
                    source_id: "title".into(),
                    section: "title".into(),
                    start_ms: 0,
                    speaker: None,
                    body: "将被删除的纪要标题".into(),
                }],
            )
            .unwrap();
        store.delete_session(gone.id).unwrap();
        assert!(hits(&store, "删除的会议").is_empty());
        assert!(hits(&store, "纪要标题").is_empty());
        assert_eq!(hits(&store, "留下的会议").len(), 1);
    }

    #[test]
    fn minutes_hits_carry_the_meeting_title_section_and_time() {
        let (dir, store) = setup();
        let s = session(dir.path());
        store.create_session(&s).unwrap();
        store
            .set_side_docs(
                s.id,
                KIND_MINUTES,
                2,
                &[
                    SideDoc {
                        source_id: "title".into(),
                        section: "title".into(),
                        start_ms: 0,
                        speaker: None,
                        body: "产品评审".into(),
                    },
                    SideDoc {
                        source_id: "summary".into(),
                        section: "summary".into(),
                        start_ms: 0,
                        speaker: None,
                        body: "讨论了路线图".into(),
                    },
                    SideDoc {
                        source_id: "topic:0:point:0".into(),
                        section: "point".into(),
                        start_ms: 15_000,
                        speaker: None,
                        body: "延期上线".into(),
                    },
                    SideDoc {
                        source_id: "conclusion:0".into(),
                        section: "conclusion".into(),
                        start_ms: 0,
                        speaker: None,
                        body: "同意延期".into(),
                    },
                    SideDoc {
                        source_id: "todo:0".into(),
                        section: "todo".into(),
                        start_ms: 0,
                        speaker: None,
                        body: "写用户指南 周五".into(),
                    },
                    SideDoc {
                        source_id: "term:0".into(),
                        section: "term".into(),
                        start_ms: 0,
                        speaker: None,
                        body: "声纹 说话人模型 声问".into(),
                    },
                ],
            )
            .unwrap();

        let point = hits(&store, "延期上线");
        assert_eq!(point.len(), 1);
        assert_eq!(point[0].kind, KIND_MINUTES);
        assert_eq!(point[0].section, "point");
        assert_eq!(point[0].start_ms, 15_000);
        assert_eq!(point[0].meeting_title, "产品评审");
        assert_eq!(hits(&store, "路线图")[0].section, "summary");
        assert_eq!(hits(&store, "同意延期")[0].section, "conclusion");
        assert_eq!(hits(&store, "用户指南")[0].section, "todo");
        assert_eq!(hits(&store, "声问")[0].section, "term");
        assert_eq!(hits(&store, "产品评审")[0].section, "title");
    }

    #[test]
    fn pages_do_not_overlap() {
        let (dir, store) = setup();
        let s = session(dir.path());
        store.create_session(&s).unwrap();
        let mut ids = HashSet::new();
        for i in 0..51 {
            let seg = final_seg(s.id, &format!("标记词{i:02}"));
            ids.insert(id_n(&seg.id));
            store.upsert_segment(&seg).unwrap();
        }
        let first = store.search("标记词", 0).unwrap();
        assert_eq!(first.hits.len(), SEARCH_PAGE as usize);
        assert!(first.has_more);
        let second = store.search("标记词", SEARCH_PAGE).unwrap();
        assert_eq!(second.hits.len(), 1);
        assert!(!second.has_more);
        let mut seen = HashSet::new();
        for hit in first.hits.iter().chain(second.hits.iter()) {
            assert!(seen.insert(hit.source_id.clone()));
            assert!(ids.contains(&hit.source_id));
        }
        assert_eq!(seen.len(), 51);
    }

    /// Not part of the default suite. `cargo test -p kiku-storage --lib search_benchmark -- --ignored`
    #[test]
    #[ignore]
    fn search_benchmark_thousands_of_lines() {
        let (dir, store) = setup();
        let s = session(dir.path());
        store.create_session(&s).unwrap();
        let n = 8_000i64;
        let session_id = id_n(&s.id);
        let indexed = std::time::Instant::now();
        store
            .with(|c| {
                let tx = c.transaction()?;
                for i in 0..n {
                    let body = if i == 1234 {
                        "独特预算标记在这里".to_string()
                    } else {
                        format!("第{i}条普通字幕内容没有关键字")
                    };
                    let norm = normalize(&body);
                    tx.execute(
                        "INSERT INTO SearchDoc (SessionId, Kind, SourceId, Section, StartMs, Speaker, Body, Norm)
                         VALUES (?1, 'caption', ?2, '', ?3, NULL, ?4, ?5)",
                        params![session_id, format!("b{i:08}"), i, body, norm],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .unwrap();
        eprintln!("indexed {n} docs in {:?}", indexed.elapsed());

        let like = std::time::Instant::now();
        let short = store.search("预算", 0).unwrap();
        let like_took = like.elapsed();
        eprintln!("like 2-char -> {} hits in {like_took:?}", short.hits.len());
        assert_eq!(short.hits.len(), 1);
        assert!(short.hits[0].matched.contains("预算"));

        let fts = std::time::Instant::now();
        let many = store.search("普通字幕", 0).unwrap();
        let fts_took = fts.elapsed();
        eprintln!(
            "fts 4-char -> {} hits has_more={} in {fts_took:?}",
            many.hits.len(),
            many.has_more
        );
        assert_eq!(many.hits.len(), SEARCH_PAGE as usize);
        assert!(many.has_more);
        assert!(
            like_took < Duration::from_millis(2000),
            "like {like_took:?}"
        );
        assert!(fts_took < Duration::from_millis(2000), "fts {fts_took:?}");
    }
}
