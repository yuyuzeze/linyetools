//! SQLite session/segment/job store, tracked with `PRAGMA user_version`. Versions 1–4 are the .NET
//! `SqliteTranscriptRepository` schemas; v5 adds `TranscriptSegment.Speaker`. v6 adds the FTS5
//! search index. One connection behind a mutex: a desktop app with low write concurrency.

use crate::StorageError;
use kiku_core::time::{duration_to_ticks, now_utc, parse_iso, ticks_to_duration, to_iso, Instant};
use kiku_core::{
    id_n, stored_state, MeetingSession, StoredSegment, StoredSession, TranscriptSegment,
    TranscriptStatus, TranslationJob,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

pub const SCHEMA_VERSION: i64 = 6;

const CREATE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS MeetingSession (
    Id                  TEXT PRIMARY KEY,
    StartedAt           TEXT NOT NULL,
    EndedAt             TEXT,
    RecognitionLanguage TEXT NOT NULL,
    OutputDirectory     TEXT NOT NULL,
    RecordingPath       TEXT,
    State               TEXT NOT NULL,
    TranslationEnabled  INTEGER,
    TranslationSource   TEXT,
    TranslationTarget   TEXT,
    TranslationModel    TEXT,
    CreatedAt           TEXT NOT NULL,
    UpdatedAt           TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS TranscriptSegment (
    Id             TEXT PRIMARY KEY,
    SessionId      TEXT NOT NULL,
    SequenceNumber INTEGER NOT NULL,
    StartTicks     INTEGER NOT NULL,
    EndTicks       INTEGER NOT NULL,
    Language       TEXT NOT NULL,
    Text           TEXT NOT NULL,
    Translation    TEXT,
    Status         TEXT NOT NULL,
    Confidence     REAL,
    CreatedAt      TEXT NOT NULL,
    UpdatedAt      TEXT NOT NULL,
    Speaker        TEXT NULL,
    FOREIGN KEY (SessionId) REFERENCES MeetingSession(Id)
);
CREATE UNIQUE INDEX IF NOT EXISTS IX_Segment_Session_Seq
    ON TranscriptSegment (SessionId, SequenceNumber);
CREATE TABLE IF NOT EXISTS TranslationJob (
    Id             TEXT PRIMARY KEY,
    SessionId      TEXT NOT NULL,
    SegmentId      TEXT NOT NULL,
    State          TEXT NOT NULL,
    AttemptCount   INTEGER NOT NULL DEFAULT 0,
    NextAttemptAt  TEXT,
    LastErrorCode  TEXT,
    LastError      TEXT,
    SourceLanguage TEXT NOT NULL DEFAULT 'ja',
    TargetLanguage TEXT NOT NULL DEFAULT 'zh',
    PromptVersion  INTEGER NOT NULL DEFAULT 1,
    Model          TEXT NOT NULL DEFAULT '',
    CreatedAt      TEXT NOT NULL,
    UpdatedAt      TEXT NOT NULL,
    FOREIGN KEY (SessionId) REFERENCES MeetingSession(Id),
    FOREIGN KEY (SegmentId) REFERENCES TranscriptSegment(Id)
);
CREATE INDEX IF NOT EXISTS IX_Session_State ON MeetingSession (State);
CREATE UNIQUE INDEX IF NOT EXISTS IX_TranslationJob_ActiveSegment
    ON TranslationJob (SegmentId)
    WHERE State IN ('Pending','InProgress','RetryScheduled');
"#;

const MIGRATE_V1_V2: &str = r#"
ALTER TABLE TranslationJob ADD COLUMN NextAttemptAt TEXT;
ALTER TABLE TranslationJob ADD COLUMN LastErrorCode TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS IX_TranslationJob_ActiveSegment
    ON TranslationJob (SegmentId)
    WHERE State IN ('Pending','InProgress','RetryScheduled');
"#;

const MIGRATE_V2_V3: &str = r#"
ALTER TABLE TranslationJob ADD COLUMN SourceLanguage TEXT NOT NULL DEFAULT 'ja';
ALTER TABLE TranslationJob ADD COLUMN TargetLanguage TEXT NOT NULL DEFAULT 'zh';
ALTER TABLE TranslationJob ADD COLUMN PromptVersion INTEGER NOT NULL DEFAULT 1;
ALTER TABLE MeetingSession ADD COLUMN TranslationEnabled INTEGER;
ALTER TABLE MeetingSession ADD COLUMN TranslationSource TEXT;
ALTER TABLE MeetingSession ADD COLUMN TranslationTarget TEXT;
"#;

const MIGRATE_V3_V4: &str = r#"
ALTER TABLE TranslationJob ADD COLUMN Model TEXT NOT NULL DEFAULT '';
ALTER TABLE MeetingSession ADD COLUMN TranslationModel TEXT;
"#;

/// Speaker label ("S1", ...) from local voiceprint clustering; NULL for older rows.
const MIGRATE_V4_V5: &str = r#"
ALTER TABLE TranscriptSegment ADD COLUMN Speaker TEXT NULL;
"#;

const SESSION_COLUMNS: &str = "Id, StartedAt, EndedAt, RecognitionLanguage, OutputDirectory, RecordingPath, State, \
     TranslationEnabled, TranslationSource, TranslationTarget, TranslationModel, \
     (SELECT COUNT(*) FROM TranscriptSegment WHERE SessionId = MeetingSession.Id) AS SegCount";

const SEGMENT_COLUMNS: &str =
    "Id, SessionId, SequenceNumber, StartTicks, EndTicks, Language, Text, Translation, Status, Confidence, CreatedAt, Speaker";

const JOB_COLUMNS: &str = "Id, SessionId, SegmentId, State, AttemptCount, NextAttemptAt, LastErrorCode, CreatedAt, \
     UpdatedAt, SourceLanguage, TargetLanguage, PromptVersion, Model";

pub struct TranscriptStore {
    path: PathBuf,
    conn: Mutex<Option<Connection>>,
}

type Result<T> = std::result::Result<T, StorageError>;

impl TranscriptStore {
    /// Does not touch the disk; the database opens on first use (or [`Self::initialize`]).
    pub fn new(database_path: impl Into<PathBuf>) -> Self {
        Self { path: database_path.into(), conn: Mutex::new(None) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens the database, applies pragmas, and creates or migrates the schema.
    pub fn initialize(&self) -> Result<()> {
        self.with(|_| Ok(()))
    }

    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            *guard = Some(open(&self.path)?);
        }
        f(guard.as_mut().expect("connection opened above"))
    }

    pub fn create_session(&self, s: &MeetingSession) -> Result<()> {
        let now = to_iso(&now_utc());
        self.with(|c| {
            c.execute(
                "INSERT INTO MeetingSession
                    (Id, StartedAt, EndedAt, RecognitionLanguage, OutputDirectory, RecordingPath, State,
                     TranslationEnabled, TranslationSource, TranslationTarget, TranslationModel, CreatedAt, UpdatedAt)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
                 ON CONFLICT(Id) DO NOTHING",
                params![
                    id_n(&s.id),
                    to_iso(&s.started_at),
                    s.ended_at.as_ref().map(to_iso),
                    s.recognition_language,
                    s.output_directory,
                    s.recording_path,
                    stored_state::RUNNING,
                    s.translation_enabled.map(i64::from),
                    s.translation_source,
                    s.translation_target,
                    s.translation_model,
                    now,
                ],
            )?;
            Ok(())
        })
    }

    /// Idempotent upsert keyed by segment id; new rows get the next per-session sequence number.
    pub fn upsert_segment(&self, s: &TranscriptSegment) -> Result<()> {
        let now = to_iso(&now_utc());
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "INSERT INTO TranscriptSegment
                    (Id, SessionId, SequenceNumber, StartTicks, EndTicks, Language, Text, Translation, Status, Confidence, CreatedAt, UpdatedAt, Speaker)
                 VALUES
                    (?1, ?2,
                     (SELECT COALESCE(MAX(SequenceNumber), 0) + 1 FROM TranscriptSegment WHERE SessionId = ?2),
                     ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(Id) DO UPDATE SET
                    StartTicks = ?3, EndTicks = ?4, Language = ?5, Text = ?6,
                    Translation = ?7, Status = ?8, Confidence = ?9, UpdatedAt = ?11, Speaker = ?12",
                params![
                    id_n(&s.id),
                    id_n(&s.session_id),
                    duration_to_ticks(s.start),
                    duration_to_ticks(s.end),
                    s.language,
                    s.text,
                    s.translation,
                    s.status.as_str(),
                    s.confidence,
                    to_iso(&s.created_at),
                    now,
                    s.speaker,
                ],
            )
            .map_err(|e| constraint(e, "字幕写入违反约束（会话不存在或外键错误）。"))?;
            crate::search::index_segment(&tx, s)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn complete_session(&self, id: Uuid, ended_at: Instant) -> Result<()> {
        self.set_session_state(id, stored_state::COMPLETED, Some(ended_at))
    }

    pub fn set_session_state(&self, id: Uuid, state: &str, ended_at: Option<Instant>) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE MeetingSession SET State = ?1, EndedAt = COALESCE(?2, EndedAt), UpdatedAt = ?3 WHERE Id = ?4",
                params![state, ended_at.as_ref().map(to_iso), to_iso(&now_utc()), id_n(&id)],
            )?;
            Ok(())
        })
    }

    pub fn set_recording_path(&self, id: Uuid, path: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE MeetingSession SET RecordingPath = ?1, UpdatedAt = ?2 WHERE Id = ?3",
                params![path, to_iso(&now_utc()), id_n(&id)],
            )?;
            Ok(())
        })
    }

    pub fn get_session(&self, id: Uuid) -> Result<Option<StoredSession>> {
        self.with(|c| {
            let sql = format!("SELECT {SESSION_COLUMNS} FROM MeetingSession WHERE Id = ?1");
            c.query_row(&sql, [id_n(&id)], read_session).optional()?.transpose()
        })
    }

    pub fn get_most_recent_session(&self) -> Result<Option<StoredSession>> {
        Ok(self.get_recent_sessions(1)?.into_iter().next())
    }

    /// Newest first; `limit` is clamped to 1..=100.
    pub fn get_recent_sessions(&self, limit: i64) -> Result<Vec<StoredSession>> {
        let limit = limit.clamp(1, 100);
        self.query_sessions(
            &format!("SELECT {SESSION_COLUMNS} FROM MeetingSession ORDER BY StartedAt DESC LIMIT ?1"),
            params![limit],
        )
    }

    /// Sessions never completed or recovered (crash-recovery candidates), oldest first.
    pub fn get_incomplete_sessions(&self) -> Result<Vec<StoredSession>> {
        self.query_sessions(
            &format!(
                "SELECT {SESSION_COLUMNS} FROM MeetingSession WHERE State NOT IN (?1, ?2) ORDER BY StartedAt"
            ),
            params![stored_state::COMPLETED, stored_state::RECOVERED],
        )
    }

    fn query_sessions(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<StoredSession>> {
        self.with(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map(p, read_session)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r??);
            }
            Ok(out)
        })
    }

    /// Final segments ordered by sequence number.
    pub fn get_segments(&self, session_id: Uuid) -> Result<Vec<StoredSegment>> {
        self.with(|c| {
            let sql = format!(
                "SELECT {SEGMENT_COLUMNS} FROM TranscriptSegment WHERE SessionId = ?1 ORDER BY SequenceNumber"
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([id_n(&session_id)], read_segment)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r??);
            }
            Ok(out)
        })
    }

    pub fn get_segment(&self, id: Uuid) -> Result<Option<TranscriptSegment>> {
        self.with(|c| {
            let sql = format!("SELECT {SEGMENT_COLUMNS} FROM TranscriptSegment WHERE Id = ?1");
            Ok(c.query_row(&sql, [id_n(&id)], read_segment)
                .optional()?
                .transpose()?
                .map(|s| s.segment))
        })
    }

    /// Reassigns one line to another speaker label (`None` clears it). False when the line is gone.
    pub fn set_segment_speaker(&self, segment_id: Uuid, speaker: Option<&str>) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction()?;
            let n = tx.execute(
                "UPDATE TranscriptSegment SET Speaker=?1, UpdatedAt=?2 WHERE Id=?3",
                params![speaker, to_iso(&now_utc()), id_n(&segment_id)],
            )?;
            crate::search::reindex_segment(&tx, segment_id)?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    /// Gives a line new text and end (a fragment joined to it, see `kiku_core::fragment`). The
    /// translation is left alone: a pending job reads the text when it runs. False when the line
    /// is gone.
    pub fn extend_segment(&self, segment_id: Uuid, text: &str, end: std::time::Duration) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction()?;
            let n = tx.execute(
                "UPDATE TranscriptSegment SET Text=?1, EndTicks=?2, UpdatedAt=?3 WHERE Id=?4",
                params![text, duration_to_ticks(end), to_iso(&now_utc()), id_n(&segment_id)],
            )?;
            crate::search::reindex_segment(&tx, segment_id)?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    /// Deletes one line with its translation jobs and search entries. Later lines keep their
    /// sequence numbers. False when the line was already gone.
    pub fn delete_segment(&self, segment_id: Uuid) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction()?;
            let key = id_n(&segment_id);
            tx.execute("DELETE FROM SearchDoc WHERE SourceId = ?1", [&key])?;
            tx.execute("DELETE FROM TranslationJob WHERE SegmentId = ?1", [&key])?;
            let n = tx.execute("DELETE FROM TranscriptSegment WHERE Id = ?1", [&key])?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    /// Deletes a session and its dependent rows in one transaction.
    pub fn delete_session(&self, id: Uuid) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            let key = id_n(&id);
            tx.execute("DELETE FROM SearchDoc WHERE SessionId = ?1", [&key])?;
            tx.execute("DELETE FROM SearchSide WHERE SessionId = ?1", [&key])?;
            tx.execute("DELETE FROM TranslationJob WHERE SessionId = ?1", [&key])?;
            tx.execute("DELETE FROM TranscriptSegment WHERE SessionId = ?1", [&key])?;
            tx.execute("DELETE FROM MeetingSession WHERE Id = ?1", [&key])?;
            tx.commit().map_err(|e| StorageError::new("delete_session_failed", "删除会议数据库记录失败，未提交部分删除。", e))?;
            tracing::info!(session = %key, "deleted meeting session and its dependent rows");
            Ok(())
        })
    }

    // ----- translation jobs -----

    pub fn create_translation_job(&self, j: &TranslationJob) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO TranslationJob
                    (Id, SessionId, SegmentId, State, AttemptCount, NextAttemptAt, LastErrorCode, LastError,
                     SourceLanguage, TargetLanguage, PromptVersion, Model, CreatedAt, UpdatedAt)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params_from_iter(job_params(j)),
            )
            .map_err(|e| constraint(e, "已存在该字幕的有效翻译任务或外键错误。"))?;
            Ok(())
        })
    }

    pub fn update_translation_job(&self, j: &TranslationJob) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE TranslationJob SET
                    State = ?2, AttemptCount = ?3, NextAttemptAt = ?4,
                    LastErrorCode = ?5, LastError = ?5, UpdatedAt = ?6
                 WHERE Id = ?1",
                params![
                    id_n(&j.id),
                    j.state.as_str(),
                    j.attempt_count,
                    j.next_attempt_at.as_ref().map(to_iso),
                    j.last_error_code,
                    to_iso(&j.updated_at),
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_active_job_for_segment(&self, segment_id: Uuid) -> Result<Option<TranslationJob>> {
        self.with(|c| {
            let sql = format!(
                "SELECT {JOB_COLUMNS} FROM TranslationJob
                 WHERE SegmentId = ?1 AND State IN ('Pending','InProgress','RetryScheduled') LIMIT 1"
            );
            c.query_row(&sql, [id_n(&segment_id)], read_job).optional()?.transpose()
        })
    }

    /// Pending or RetryScheduled jobs, oldest first.
    pub fn get_resumable_jobs(&self) -> Result<Vec<TranslationJob>> {
        self.query_jobs(
            &format!(
                "SELECT {JOB_COLUMNS} FROM TranslationJob WHERE State IN ('Pending','RetryScheduled') ORDER BY CreatedAt"
            ),
            params![],
        )
    }

    /// Resets lingering InProgress jobs to Pending; returns how many.
    pub fn recover_in_progress_jobs(&self) -> Result<usize> {
        self.with(|c| {
            Ok(c.execute(
                "UPDATE TranslationJob SET State='Pending', UpdatedAt=?1 WHERE State='InProgress'",
                [to_iso(&now_utc())],
            )?)
        })
    }

    pub fn get_jobs_for_session(&self, session_id: Uuid) -> Result<Vec<TranslationJob>> {
        self.query_jobs(
            &format!("SELECT {JOB_COLUMNS} FROM TranslationJob WHERE SessionId = ?1 ORDER BY CreatedAt"),
            params![id_n(&session_id)],
        )
    }

    fn query_jobs(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<TranslationJob>> {
        self.with(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map(p, read_job)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r??);
            }
            Ok(out)
        })
    }

    /// Stores a translation (or `None` on failure) and status; never touches the original text.
    pub fn set_segment_translation(
        &self,
        segment_id: Uuid,
        translation: Option<&str>,
        status: TranscriptStatus,
    ) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "UPDATE TranscriptSegment SET Translation=?1, Status=?2, UpdatedAt=?3 WHERE Id=?4",
                params![translation, status.as_str(), to_iso(&now_utc()), id_n(&segment_id)],
            )?;
            crate::search::reindex_segment(&tx, segment_id)?;
            tx.commit()?;
            Ok(())
        })
    }
}

fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let init = || -> std::result::Result<Connection, StorageError> {
        let mut c = Connection::open(path)?;
        c.execute_batch("PRAGMA foreign_keys=ON;")?;
        // journal_mode returns a row, so it cannot go through execute_batch.
        let _: String = c.query_row("PRAGMA journal_mode=WAL;", [], |r| r.get(0))?;
        let version: i64 = c.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
        if version == 0 {
            c.execute_batch(CREATE_SQL)?;
            c.execute_batch(crate::search::SEARCH_SCHEMA)?;
            c.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))?;
        } else if version > SCHEMA_VERSION {
            return Err(StorageError::msg(
                "schema_newer",
                format!("数据库 schema 版本 {version} 高于本程序支持的 {SCHEMA_VERSION}，拒绝打开以免破坏数据。"),
            ));
        } else if version < SCHEMA_VERSION {
            migrate(&mut c, version)?;
        }
        Ok(c)
    };
    init().map_err(|e| match e {
        StorageError::Sqlite(inner) => {
            StorageError::new("db_init_failed", "数据库初始化失败（可能文件损坏或不是有效的数据库）。", inner)
        }
        other => other,
    })
}

/// Explicit, transactional migrations; data is preserved and a failure never rebuilds the file.
fn migrate(c: &mut Connection, mut from: i64) -> Result<()> {
    let steps: [(i64, &str); 4] = [(1, MIGRATE_V1_V2), (2, MIGRATE_V2_V3), (3, MIGRATE_V3_V4), (4, MIGRATE_V4_V5)];
    for (version, sql) in steps {
        if from != version {
            continue;
        }
        let run = |c: &mut Connection| -> rusqlite::Result<()> {
            let tx = c.transaction()?;
            tx.execute_batch(sql)?;
            tx.commit()?;
            c.execute_batch(&format!("PRAGMA user_version={};", version + 1))
        };
        run(c).map_err(|e| {
            StorageError::new("migration_failed", format!("数据库从版本 {from} 迁移失败；未做破坏性重建，原数据保留。"), e)
        })?;
        tracing::info!("migrated database schema v{} -> v{}", version, version + 1);
        from = version + 1;
    }
    if from == 5 {
        migrate_search(c)?;
        from = 6;
    }
    if from != SCHEMA_VERSION {
        return Err(StorageError::msg(
            "migration_failed",
            format!("数据库停在版本 {from}，本程序需要 {SCHEMA_VERSION}。"),
        ));
    }
    Ok(())
}

fn migrate_search(c: &mut Connection) -> Result<()> {
    const MSG: &str = "数据库从版本 5 迁移到搜索索引失败；未做破坏性重建，原数据保留。";
    let tx = c.transaction().map_err(|e| StorageError::new("migration_failed", MSG, e))?;
    tx.execute_batch(crate::search::SEARCH_SCHEMA).map_err(|e| StorageError::new("migration_failed", MSG, e))?;
    tx.execute("DELETE FROM SearchDoc", []).map_err(|e| StorageError::new("migration_failed", MSG, e))?;
    crate::search::backfill_search(&tx).map_err(|e| match e {
        StorageError::Sqlite(inner) => StorageError::new("migration_failed", MSG, inner),
        other => other,
    })?;
    tx.commit().map_err(|e| StorageError::new("migration_failed", MSG, e))?;
    c.execute_batch("PRAGMA user_version=6;")
        .map_err(|e| StorageError::new("migration_failed", "搜索索引已写入，但未能记下 schema 版本。", e))?;
    tracing::info!("migrated database schema v5 -> v6");
    Ok(())
}

fn constraint(e: rusqlite::Error, message: &str) -> StorageError {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => StorageError::new("constraint", message, e),
        _ => StorageError::Sqlite(e),
    }
}

fn job_params(j: &TranslationJob) -> Vec<Box<dyn rusqlite::ToSql>> {
    vec![
        Box::new(id_n(&j.id)),
        Box::new(id_n(&j.session_id)),
        Box::new(id_n(&j.segment_id)),
        Box::new(j.state.as_str()),
        Box::new(j.attempt_count),
        Box::new(j.next_attempt_at.as_ref().map(to_iso)),
        Box::new(j.last_error_code.clone()),
        Box::new(j.source_language.clone()),
        Box::new(j.target_language.clone()),
        Box::new(j.prompt_version),
        Box::new(j.model.clone()),
        Box::new(to_iso(&j.created_at)),
        Box::new(to_iso(&j.updated_at)),
    ]
}

// Row readers return a nested Result so bad stored text (an unparsable date or enum) surfaces as a
// StorageError instead of a panic.

fn uuid_col(row: &Row, i: usize) -> rusqlite::Result<std::result::Result<Uuid, StorageError>> {
    let s: String = row.get(i)?;
    Ok(Uuid::parse_str(&s).map_err(|_| StorageError::corrupt(format!("bad id {s:?}"))))
}

fn date_col(row: &Row, i: usize) -> rusqlite::Result<std::result::Result<Instant, StorageError>> {
    let s: String = row.get(i)?;
    Ok(parse_iso(&s).ok_or_else(|| StorageError::corrupt(format!("bad timestamp {s:?}"))))
}

fn opt_date_col(row: &Row, i: usize) -> rusqlite::Result<std::result::Result<Option<Instant>, StorageError>> {
    let s: Option<String> = row.get(i)?;
    Ok(match s {
        None => Ok(None),
        Some(s) => parse_iso(&s).map(Some).ok_or_else(|| StorageError::corrupt(format!("bad timestamp {s:?}"))),
    })
}

type RowResult<T> = rusqlite::Result<std::result::Result<T, StorageError>>;

fn read_session(r: &Row) -> RowResult<StoredSession> {
    let id = uuid_col(r, 0)?;
    let started = date_col(r, 1)?;
    let ended = opt_date_col(r, 2)?;
    let enabled: Option<i64> = r.get(7)?;
    let build = || -> std::result::Result<StoredSession, StorageError> {
        Ok(StoredSession {
            session: MeetingSession {
                id: id?,
                started_at: started?,
                ended_at: ended?,
                recognition_language: r.get(3)?,
                output_directory: r.get(4)?,
                recording_path: r.get(5)?,
                translation_enabled: enabled.map(|v| v != 0),
                translation_source: r.get(8)?,
                translation_target: r.get(9)?,
                translation_model: r.get(10)?,
            },
            state: r.get(6)?,
            segment_count: r.get(11)?,
        })
    };
    Ok(build())
}

fn read_segment(r: &Row) -> RowResult<StoredSegment> {
    let id = uuid_col(r, 0)?;
    let sid = uuid_col(r, 1)?;
    let created = date_col(r, 10)?;
    let status: String = r.get(8)?;
    let speaker: Option<String> = r.get(11)?;
    let build = || -> std::result::Result<StoredSegment, StorageError> {
        Ok(StoredSegment {
            segment: TranscriptSegment {
                id: id?,
                session_id: sid?,
                start: ticks_to_duration(r.get(3)?),
                end: ticks_to_duration(r.get(4)?),
                language: r.get(5)?,
                text: r.get(6)?,
                translation: r.get(7)?,
                status: status.parse().map_err(|_| StorageError::corrupt(format!("bad status {status:?}")))?,
                confidence: r.get(9)?,
                speaker: speaker.filter(|s| !s.trim().is_empty()),
                created_at: created?,
            },
            sequence_number: r.get(2)?,
        })
    };
    Ok(build())
}

fn read_job(r: &Row) -> RowResult<TranslationJob> {
    let id = uuid_col(r, 0)?;
    let sid = uuid_col(r, 1)?;
    let seg = uuid_col(r, 2)?;
    let state: String = r.get(3)?;
    let next = opt_date_col(r, 5)?;
    let created = date_col(r, 7)?;
    let updated = date_col(r, 8)?;
    let model: Option<String> = r.get(12)?;
    let build = || -> std::result::Result<TranslationJob, StorageError> {
        Ok(TranslationJob {
            id: id?,
            session_id: sid?,
            segment_id: seg?,
            state: state.parse().map_err(|_| StorageError::corrupt(format!("bad job state {state:?}")))?,
            attempt_count: r.get(4)?,
            next_attempt_at: next?,
            last_error_code: r.get(6)?,
            created_at: created?,
            updated_at: updated?,
            source_language: r.get(9)?,
            target_language: r.get(10)?,
            prompt_version: r.get(11)?,
            model: model.unwrap_or_default(),
        })
    };
    Ok(build())
}
