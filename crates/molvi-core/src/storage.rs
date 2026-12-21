//! SQLite local storage for dictation history, multi-stage pipeline logs, and persistent settings.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryMetadata {
    pub local_only: bool,
    pub stt_provider: String,
    pub llm_provider: String,
    pub profile: String,
    pub scene: String,
    pub style_icon: String,
    pub style_badge: String,
    pub error: String,
}
impl HistoryMetadata {
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.local_only {
            parts.push("Без облака");
        }
        for value in [
            &self.stt_provider,
            &self.llm_provider,
            &self.profile,
            &self.scene,
            &self.error,
        ] {
            let value = value.trim();
            if !matches!(value, "" | "General" | "Legacy") {
                parts.push(value);
            }
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub timestamp: String,
    pub raw_text: String,
    pub final_text: String,
    pub mode: String,
    pub target_app: String,
    pub duration_seconds: f32,
    #[serde(default)]
    pub output_outcome: String,
    #[serde(default)]
    pub metadata: HistoryMetadata,
    #[serde(default)]
    pub favorite: bool,
}

/// Shared by the history list and its export. Dates use the same UTC prefix
/// as the displayed timestamp (year, month or day).
#[derive(Clone, Debug, Default)]
pub struct HistoryFilter {
    pub query: String,
    pub application: String,
    pub date_prefix: String,
    pub favorites_only: bool,
}

/// Borrowed transcription and delivery result for one atomic history write.
pub struct NewHistoryEntry<'a> {
    pub raw_text: &'a str,
    pub final_text: &'a str,
    pub mode: &'a str,
    pub target_app: &'a str,
    pub duration_seconds: f32,
    pub outcome: &'a str,
}

pub struct QuickEntry {
    pub id: i64,
    pub time: String,
    pub text: String,
    pub icon: String,
    pub badge: String,
}

#[derive(Clone)]
pub struct HistoryStore {
    pub(crate) trial: Arc<Mutex<crate::accuracy::Trial>>,
    pub(crate) conn: Arc<Mutex<Connection>>,
}

impl HistoryStore {
    /// Opens an in-memory SQLite database (useful for testing)
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS history (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 timestamp TEXT NOT NULL,
                 raw_text TEXT NOT NULL,
                 final_text TEXT NOT NULL,
                 mode TEXT NOT NULL,
                 target_app TEXT NOT NULL,
                 duration_seconds REAL NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_history_timestamp ON history(timestamp DESC);
             CREATE TABLE IF NOT EXISTS settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;
        initialize_search(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            trial: Default::default(),
        })
    }

    /// Opens or creates the SQLite database in the platform application data folder
    pub fn open() -> Result<Self> {
        let db_path = Self::get_db_path()?;
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        tracing::info!("Opening SQLite history store at: {:?}", db_path);
        let conn = Connection::open(&db_path)?;

        // Initialize schema
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS history (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 timestamp TEXT NOT NULL,
                 raw_text TEXT NOT NULL,
                 final_text TEXT NOT NULL,
                 mode TEXT NOT NULL,
                 target_app TEXT NOT NULL,
                 duration_seconds REAL NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_history_timestamp ON history(timestamp DESC);
             CREATE TABLE IF NOT EXISTS settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;

        initialize_search(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            trial: Default::default(),
        })
    }

    /// Inserts a new transcription record into history
    pub fn insert_entry_if_enabled(
        &self,
        enabled: bool,
        raw_text: &str,
        final_text: &str,
        mode: &str,
        target_app: &str,
        duration_seconds: f32,
    ) -> Result<Option<i64>> {
        if !enabled {
            return Ok(None);
        }
        self.insert_entry(raw_text, final_text, mode, target_app, duration_seconds)
            .map(Some)
    }

    /// Inserts a new transcription record into history
    pub fn insert_entry(
        &self,
        raw_text: &str,
        final_text: &str,
        mode: &str,
        target_app: &str,
        duration_seconds: f32,
    ) -> Result<i64> {
        let now = chrono_now_iso();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());

        conn.execute(
            "INSERT INTO history (timestamp, raw_text, final_text, mode, target_app, duration_seconds)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now, raw_text, final_text, mode, target_app, duration_seconds],
        )?;

        let id = conn.last_insert_rowid();
        tracing::info!("Saved transcription history entry id={}", id);
        Ok(id)
    }

    /// Compatibility wrapper for existing embedders. Prefer [Self::record].
    #[expect(
        clippy::too_many_arguments,
        reason = "preserve the existing public Rust API"
    )]
    pub fn insert_with_outcome(
        &self,
        enabled: bool,
        raw: &str,
        text: &str,
        mode: &str,
        app: &str,
        duration: f32,
        outcome: &str,
    ) -> Result<Option<i64>> {
        self.insert_with_metadata(
            enabled,
            raw,
            text,
            mode,
            app,
            duration,
            outcome,
            &HistoryMetadata::default(),
        )
    }

    /// Compatibility wrapper for existing embedders. Prefer [Self::record].
    #[expect(
        clippy::too_many_arguments,
        reason = "preserve the existing public Rust API"
    )]
    pub fn insert_with_metadata(
        &self,
        enabled: bool,
        raw: &str,
        text: &str,
        mode: &str,
        app: &str,
        duration: f32,
        outcome: &str,
        metadata: &HistoryMetadata,
    ) -> Result<Option<i64>> {
        self.record(
            enabled,
            NewHistoryEntry {
                raw_text: raw,
                final_text: text,
                mode,
                target_app: app,
                duration_seconds: duration,
                outcome,
            },
            metadata,
        )
    }

    pub fn record(
        &self,
        enabled: bool,
        entry: NewHistoryEntry<'_>,
        metadata: &HistoryMetadata,
    ) -> Result<Option<i64>> {
        if !enabled {
            return Ok(None);
        }
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO history(timestamp,raw_text,final_text,mode,target_app,duration_seconds) VALUES(?1,?2,?3,?4,?5,?6)", params![chrono_now_iso(),entry.raw_text,entry.final_text,entry.mode,entry.target_app,entry.duration_seconds])?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO history_output(history_id,outcome,details) VALUES(?1,?2,?3)",
            params![id, entry.outcome, serde_json::to_string(metadata)?],
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    pub fn history_count(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn.query_row("SELECT COUNT(*) FROM history", [], |row| row.get(0))?)
    }

    /// Small hover view. Skip failed attempts and avoid fetching raw speech.
    pub fn quick_history(&self) -> Result<Vec<QuickEntry>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut query = conn.prepare_cached(
            "SELECT h.timestamp,h.final_text,COALESCE(o.details,'{}'),h.id
             FROM history h LEFT JOIN history_output o ON o.history_id=h.id
             WHERE length(trim(h.final_text))>0 ORDER BY h.id DESC LIMIT 10",
        )?;
        let mut local =
            conn.prepare_cached("SELECT COALESCE(strftime('%d.%m %H:%M',?1,'localtime'),?1)")?;
        let rows = query.query_map([], |row| {
            let utc = humanize_timestamp(&row.get::<_, String>(0)?);
            let meta: HistoryMetadata =
                serde_json::from_str(&row.get::<_, String>(2)?).unwrap_or_default();
            Ok(QuickEntry {
                id: row.get(3)?,
                time: local.query_row([utc], |r| r.get(0))?,
                text: row.get(1)?,
                icon: meta.style_icon,
                badge: meta.style_badge,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_recent(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        self.history_page(&HistoryFilter::default(), None, limit)
    }

    pub fn search(&self, query: &str) -> Result<Vec<HistoryEntry>> {
        self.history_page(
            &HistoryFilter {
                query: query.into(),
                ..Default::default()
            },
            None,
            50,
        )
    }

    /// Keyset pagination prevents rows from shifting when dictation continues
    /// during an export. All filter predicates run before the page limit.
    pub fn history_page(
        &self,
        filter: &HistoryFilter,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>> {
        self.filtered_page(filter, before, limit, None)
    }

    /// The desktop date filter always uses the same local day as the list.
    /// Exports keep the UTC timestamp even when filtered by a local day.
    pub fn local_history_page(
        &self,
        filter: &HistoryFilter,
        before: Option<i64>,
        limit: usize,
        export_utc: bool,
    ) -> Result<Vec<HistoryEntry>> {
        self.filtered_page(filter, before, limit, Some(export_utc))
    }

    pub fn history_entry(&self, id: i64) -> Result<Option<HistoryEntry>> {
        let page = self.history_page(&HistoryFilter::default(), id.checked_add(1), 1)?;
        Ok(page.into_iter().find(|row| row.id == id))
    }

    fn filtered_page(
        &self,
        filter: &HistoryFilter,
        before: Option<i64>,
        limit: usize,
        local_filter: Option<bool>,
    ) -> Result<Vec<HistoryEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let query = filter.query.trim();
        let fts = !query.is_empty()
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='history_fts')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
        let mut sql = String::from(
            "SELECT h.id, h.timestamp, h.raw_text, h.final_text, h.mode, h.target_app, h.duration_seconds,
                    COALESCE(o.outcome, 'Не проверено'), COALESCE(o.details, '{}'), COALESCE(o.favorite, 0)
             FROM history h LEFT JOIN history_output o ON o.history_id = h.id
             WHERE h.id <= ?1 AND (?2 = 0 OR o.favorite = 1)"
        );
        let mut args = vec![
            rusqlite::types::Value::from(before.map_or(i64::MAX, |id| id.saturating_sub(1))),
            (filter.favorites_only as i64).into(),
        ];
        let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        if fts {
            let pattern = terms
                .iter()
                .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ");
            sql.push_str(" AND h.id IN (SELECT rowid FROM history_fts WHERE history_fts MATCH ?3)");
            args.push(pattern.into());
        }
        sql.push_str(" ORDER BY h.id DESC");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
        let application = filter.application.trim().to_lowercase();
        let date = filter.date_prefix.trim();
        let mut results = Vec::new();
        let mut convert = conn.prepare_cached("SELECT COALESCE(datetime(?1, 'localtime'), ?1)")?;
        while let Some(row) = rows.next()? {
            let utc = humanize_timestamp(&row.get::<_, String>(1)?);
            let filtered = if local_filter.is_some() {
                convert.query_row([&utc], |r| r.get::<_, String>(0))?
            } else {
                utc.clone()
            };
            if !filtered.starts_with(date) {
                continue;
            }
            let timestamp = if local_filter == Some(true) {
                utc
            } else {
                filtered
            };
            let target_app: String = row.get(5)?;
            if !application.is_empty() && !target_app.to_lowercase().contains(&application) {
                continue;
            }
            let raw_text: String = row.get(2)?;
            let final_text: String = row.get(3)?;
            if !fts && !terms.is_empty() {
                let both = format!("{raw_text} {final_text}").to_lowercase();
                if !terms.iter().all(|term| both.contains(term)) {
                    continue;
                }
            }
            results.push(HistoryEntry {
                id: row.get(0)?,
                timestamp,
                raw_text,
                final_text,
                target_app,
                mode: row.get(4)?,
                duration_seconds: row.get(6)?,
                output_outcome: row.get(7)?,
                metadata: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
                favorite: row.get(9)?,
            });
            if results.len() == limit {
                break;
            }
        }
        Ok(results)
    }

    pub fn set_history_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let changed = conn.execute(
            "INSERT INTO history_output(history_id,outcome,favorite)
                SELECT id,'Не проверено',?2 FROM history WHERE id=?1
                ON CONFLICT(history_id) DO UPDATE SET favorite=excluded.favorite",
            params![id, favorite],
        )?;
        anyhow::ensure!(changed == 1, "Запись уже удалена");
        Ok(())
    }

    /// Preserve the source and reject stale edits. SQLite triggers keep FTS in sync.
    pub fn update_history_text(&self, id: i64, previous: &str, updated: &str) -> Result<()> {
        self.update_history_correction(id, previous, updated, None)
            .map(|_| ())
    }

    /// Count identical manual corrections in distinct surviving rows of the
    /// same application. The hash is a comparison key, not encryption. It is
    /// deleted with history and never added to exports, prompts or dictionary.
    pub fn update_history_correction(
        &self,
        id: i64,
        previous: &str,
        updated: &str,
        correction: Option<(&str, &str)>,
    ) -> Result<usize> {
        anyhow::ensure!(!updated.trim().is_empty(), "Пустой текст нельзя сохранить");
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        let changed = tx.execute(
            "UPDATE history SET final_text=?3 WHERE id=?1 AND final_text=?2",
            params![id, previous, updated],
        )?;
        anyhow::ensure!(
            changed == 1,
            "Запись изменилась или удалена. Обновите список."
        );
        let count = if let Some((source, replacement)) = correction {
            let key =
                crate::sha256_hex(format!("{}\0{}", source.to_lowercase(), replacement).as_bytes());
            tx.execute(
                "INSERT INTO history_output(history_id,outcome,manual_edit)
                 VALUES(?1,'Не проверено',?2)
                 ON CONFLICT(history_id) DO UPDATE SET manual_edit=excluded.manual_edit",
                params![id, key],
            )?;
            tx.query_row(
                "SELECT COUNT(*) FROM history_output o JOIN history h ON h.id=o.history_id
                 WHERE manual_edit=?1 AND h.target_app = (SELECT target_app FROM history WHERE id=?2) COLLATE NOCASE",
                params![key, id], |r| r.get::<_,usize>(0),
            )?
        } else {
            tx.execute(
                "UPDATE history_output SET manual_edit=NULL WHERE history_id=?1",
                [id],
            )?;
            0
        };
        tx.commit()?;
        Ok(count)
    }

    pub fn delete_entry(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let changed = conn.execute("DELETE FROM history WHERE id = ?1", params![id])?;
        self.trial.lock().unwrap().remove(id);
        anyhow::ensure!(changed == 1, "Запись уже удалена");
        Ok(())
    }

    /// Deletes every history record (used by "Clear all history").
    /// Returns the number of deleted rows.
    pub fn delete_all(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let deleted = conn.execute("DELETE FROM history", [])?;
        self.trial.lock().unwrap().clear();
        tracing::info!("Deleted all {} history record(s)", deleted);
        Ok(deleted)
    }

    pub fn count_expired(&self, days: u32) -> Result<usize> {
        self.expired_entries(days, false)
    }

    /// Applies the retention policy: deletes records older than `days`.
    /// `0` means "keep forever" and is a no-op. Returns the number of purged rows.
    ///
    /// Timestamps are stored as `D+<days since epoch> HH:MM:SS` (see chrono_now_iso),
    /// so the age can be compared without a date-time library.
    pub fn purge_older_than(&self, days: u32) -> Result<usize> {
        self.expired_entries(days, true)
    }

    fn expired_entries(&self, days: u32, delete: bool) -> Result<usize> {
        if days == 0 {
            return Ok(0);
        }
        let now_days = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() / 86_400)
            .unwrap_or(0);
        let cutoff = now_days.saturating_sub(days as u64) as i64;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let predicate = "FROM history WHERE timestamp LIKE 'D+%'
               AND CAST(substr(timestamp, 3, instr(timestamp, ' ') - 3) AS INTEGER) < ?1";
        if !delete {
            return Ok(conn.query_row(
                &format!("SELECT COUNT(*) {predicate}"),
                [cutoff],
                |row| row.get(0),
            )?);
        }
        let deleted = conn.execute(&format!("DELETE {predicate}"), [cutoff])?;
        if deleted > 0 {
            self.trial.lock().unwrap().clear();
            tracing::info!(
                "Retention: purged {} record(s) older than {} day(s)",
                deleted,
                days
            );
        }
        Ok(deleted)
    }

    /// Reads a persistent setting
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = stmt.query(params![key])?;

        if let Some(row) = rows.next()? {
            let val: String = row.get(0)?;
            Ok(Some(val))
        } else {
            Ok(None)
        }
    }

    /// Snapshot used to assemble an atomic settings migration in an isolated in-memory store.
    pub fn settings_entries(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut query = conn.prepare("SELECT key,value FROM settings ORDER BY key")?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Sets or updates a persistent setting
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Applies several persistent settings in one atomic SQLite transaction.
    ///
    /// Either every entry is committed or none is: if any statement fails the
    /// transaction is rolled back and the previous values remain intact. Keys
    /// that are not part of `entries` are left untouched. A duplicated key
    /// keeps the last value in the slice.
    pub fn set_settings_batch(&self, entries: &[(&str, String)]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            for (key, value) in entries {
                stmt.execute(params![key, value])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn get_db_path() -> Result<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            if let Ok(app_data) = std::env::var("APPDATA") {
                return Ok(PathBuf::from(app_data)
                    .join("Molviflow")
                    .join("molviflow.db"));
            }
        }

        if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
            return Ok(PathBuf::from(home).join(".molviflow").join("molviflow.db"));
        }

        Err(anyhow!(
            "Cannot resolve application data directory for SQLite database"
        ))
    }
}

fn initialize_search(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS history_output(history_id INTEGER PRIMARY KEY, outcome TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS history_output_delete AFTER DELETE ON history BEGIN DELETE FROM history_output WHERE history_id=old.id; END;")?;
    let columns = conn
        .prepare("PRAGMA table_info(history_output)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|column| column == "details") {
        conn.execute(
            "ALTER TABLE history_output ADD COLUMN details TEXT NOT NULL DEFAULT '{}'",
            [],
        )?;
    }
    if !columns.iter().any(|column| column == "favorite") {
        conn.execute(
            "ALTER TABLE history_output ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !columns.iter().any(|column| column == "manual_edit") {
        conn.execute("ALTER TABLE history_output ADD COLUMN manual_edit TEXT", [])?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_history_manual_edit ON history_output(manual_edit)
         WHERE manual_edit IS NOT NULL",
        [],
    )?;
    let fts5: bool = conn.query_row(
        "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
        [],
        |row| row.get(0),
    )?;
    if !fts5 {
        return Ok(());
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='history_fts')",
        [],
        |row| row.get(0),
    )?;
    conn.execute_batch("SAVEPOINT history_search;
        CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(raw_text, final_text, content='history', content_rowid='id', tokenize='unicode61');
        CREATE TRIGGER IF NOT EXISTS history_search_insert AFTER INSERT ON history BEGIN
            INSERT INTO history_fts(rowid,raw_text,final_text) VALUES(new.id,new.raw_text,new.final_text);
        END;
        CREATE TRIGGER IF NOT EXISTS history_search_delete AFTER DELETE ON history BEGIN
            INSERT INTO history_fts(history_fts,rowid,raw_text,final_text) VALUES('delete',old.id,old.raw_text,old.final_text);
        END;
        CREATE TRIGGER IF NOT EXISTS history_search_update AFTER UPDATE ON history BEGIN
            INSERT INTO history_fts(history_fts,rowid,raw_text,final_text) VALUES('delete',old.id,old.raw_text,old.final_text);
            INSERT INTO history_fts(rowid,raw_text,final_text) VALUES(new.id,new.raw_text,new.final_text);
        END;")?;
    if !exists {
        conn.execute("INSERT INTO history_fts(history_fts) VALUES('rebuild')", [])?;
    }
    conn.execute_batch("RELEASE history_search;")?;
    Ok(())
}

fn chrono_now_iso() -> String {
    let now = std::time::SystemTime::now();
    let duration = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();

    // Format simple readable timestamp YYYY-MM-DD HH:MM:SS
    let days = secs / 86400;
    let time_in_day = secs % 86400;
    let hours = time_in_day / 3600;
    let mins = (time_in_day % 3600) / 60;
    let s = time_in_day % 60;

    // Approximate date representation (or use chrono crate)
    format!("D+{} {:02}:{:02}:{:02}", days, hours, mins, s)
}

/// Converts the internal storage timestamp (`D+<days since epoch> HH:MM:SS`) into a
/// human-readable `YYYY-MM-DD HH:MM:SS` string. Already human-readable values are
/// returned unchanged, so both old and new database rows render nicely.
pub fn humanize_timestamp(raw: &str) -> String {
    let Some(rest) = raw.strip_prefix("D+") else {
        return raw.to_string();
    };
    let mut parts = rest.splitn(2, ' ');
    let days: i64 = match parts.next().and_then(|d| d.parse().ok()) {
        Some(days) => days,
        None => return raw.to_string(),
    };
    let time = parts.next().unwrap_or("00:00:00").trim();
    let (year, month, day) = civil_from_days(days);
    format!("{:04}-{:02}-{:02} {}", year, month, day, time)
}

/// Days since 1970-01-01 -> (year, month, day), Howard Hinnant's civil_from_days.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_filter_and_export_share_the_local_day() {
        let store = HistoryStore::open_in_memory().unwrap();
        let id = store
            .insert_entry("тест", "тест", "RU", "editor", 1.)
            .unwrap();
        let utc = "2026-01-01 23:55:00";
        let local: String = {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE history SET timestamp=?1 WHERE id=?2",
                params![utc, id],
            )
            .unwrap();
            conn.query_row("SELECT datetime(?1, 'localtime')", [utc], |r| r.get(0))
                .unwrap()
        };
        let filter = HistoryFilter {
            date_prefix: local[..10].to_string(),
            ..Default::default()
        };
        assert_eq!(
            store.local_history_page(&filter, None, 1, false).unwrap()[0].timestamp,
            local
        );
        assert_eq!(
            store.local_history_page(&filter, None, 1, true).unwrap()[0].timestamp,
            utc
        );
        assert_eq!(store.history_entry(id).unwrap().unwrap().timestamp, utc);
        assert!(store.history_entry(id + 1).unwrap().is_none());
    }

    #[test]
    fn repeated_corrections_count_once_per_surviving_record_and_application() {
        let store = HistoryStore::open_in_memory().unwrap();
        let add = |app| {
            store
                .insert_entry("фан база", "фан база", "RU", app, 1.0)
                .unwrap()
        };
        let correct = |id| {
            store.update_history_correction(
                id,
                "фан база",
                "Fanbaza",
                Some(("фан база", "Fanbaza")),
            )
        };
        let a = add("editor.exe");
        let b = add("Editor.exe");
        let c = add("browser.exe");
        assert_eq!(correct(a).unwrap(), 1);
        assert!(correct(a).is_err());
        assert_eq!(correct(b).unwrap(), 2);
        assert_eq!(correct(c).unwrap(), 1);
        store.update_history_text(b, "Fanbaza", "фан база").unwrap();
        store.delete_entry(a).unwrap();
        assert_eq!(correct(b).unwrap(), 1);
        store.delete_all().unwrap();
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM history_output WHERE manual_edit IS NOT NULL",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn editing_preserves_source_metadata_and_index_and_rejects_stale_rows() {
        let store = HistoryStore::open_in_memory().unwrap();
        let id = store
            .insert_with_outcome(true, "исходный", "раньше", "ru", "app.exe", 1.0, "OK")
            .unwrap()
            .unwrap();
        store.insert_entry("новая", "новая", "ru", "", 0.1).unwrap();
        store.set_history_favorite(id, true).unwrap();
        store.update_history_text(id, "раньше", "сейчас").unwrap();
        assert!(store.update_history_text(id, "раньше", "позже").is_err());
        assert!(store.update_history_text(id, "сейчас", "  ").is_err());
        assert!(store.search("раньше").unwrap().is_empty());
        let row = &store.search("сейчас").unwrap()[0];
        assert_eq!(row.raw_text, "исходный");
        assert_eq!(row.output_outcome, "OK");
        assert!(row.favorite);
        assert_eq!(store.history_count().unwrap(), 2);
        store.delete_entry(id).unwrap();
        assert!(store.set_history_favorite(id, true).is_err());
        assert!(store.delete_entry(id).is_err());
        assert_eq!(store.history_count().unwrap(), 1);
        assert_eq!(store.get_recent(1).unwrap()[0].final_text, "новая");
    }

    #[test]
    fn combined_filters_run_before_limit_and_pages_ignore_newer_records() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut ids = Vec::new();
        for app in ["Почта.exe", "почта.exe", "word", "почта.exe"] {
            let id = store
                .insert_entry("молви", "Molvi", "ru", app, 0.2)
                .unwrap();
            ids.push(id);
            if ids.len() < 4 {
                store.set_history_favorite(id, true).unwrap();
            }
        }
        let mut filter = HistoryFilter {
            application: "ПОЧ".into(),
            query: "Молв".into(),
            date_prefix: store.get_recent(1).unwrap()[0].timestamp[..10].to_owned(),
            favorites_only: true,
        };
        let first = store.history_page(&filter, None, 1).unwrap()[0].id;
        assert_eq!(first, ids[1]);
        store.set_history_favorite(ids[3], true).unwrap();
        assert_eq!(
            store.history_page(&filter, Some(first), 1).unwrap()[0].id,
            ids[0]
        );
        filter.date_prefix = "1900-01".into();
        assert!(store.history_page(&filter, None, 1).unwrap().is_empty());
    }

    #[test]
    fn metadata_survives_search_and_unicode_fallback_without_audio_or_window_content() {
        let store = HistoryStore::open_in_memory().unwrap();
        let metadata = HistoryMetadata {
            local_only: true,
            stt_provider: "gigaam".into(),
            scene: "local".into(),
            ..Default::default()
        };
        let id = store
            .insert_with_metadata(
                true,
                "привет",
                "Привет мир",
                "RU",
                "editor.exe",
                1.0,
                "Ввод отправлен",
                &metadata,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            store.search("ПРИВЕТ").unwrap()[0].metadata.stt_provider,
            "gigaam"
        );
        store.conn.lock().unwrap().execute_batch("DROP TRIGGER history_search_insert; DROP TRIGGER history_search_delete; DROP TRIGGER history_search_update; DROP TABLE history_fts;").unwrap();
        assert_eq!(store.search("ПРИВЕТ").unwrap()[0].metadata.scene, "local");
        assert!(store.search("ПРИВЕТ").unwrap()[0].metadata.local_only);
        store.delete_entry(id).unwrap();
        assert!(store.search("ПРИВЕТ").unwrap().is_empty());
    }
    #[test]
    fn full_text_search_handles_cyrillic_prefixes_and_deletion() {
        let store = super::HistoryStore::open_in_memory().unwrap();
        let id = store
            .insert_entry(
                "Привет диктовка",
                "Проверка распознавания",
                "RU",
                "test",
                2.0,
            )
            .unwrap();
        assert_eq!(store.search("прив").unwrap().len(), 1);
        assert_eq!(store.search("ПРОВЕРКА расп").unwrap().len(), 1);
        assert!(store.search("\" OR *").unwrap().is_empty());
        store.delete_entry(id).unwrap();
        assert!(store.search("проверка").unwrap().is_empty());
    }

    #[test]
    fn search_index_migrates_existing_rows_without_duplicates() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE history(id INTEGER PRIMARY KEY,raw_text TEXT,final_text TEXT); INSERT INTO history VALUES(1,'старый текст','старый результат');").unwrap();
        super::initialize_search(&conn).unwrap();
        super::initialize_search(&conn).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM history_fts WHERE history_fts MATCH 'старый'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
    #[test]
    fn disabled_history_never_persists_transcripts() {
        let store = super::HistoryStore::open_in_memory().unwrap();
        assert_eq!(
            store
                .insert_entry_if_enabled(false, "private raw", "private result", "RU", "test", 1.0)
                .unwrap(),
            None
        );
        assert!(store.get_recent(10).unwrap().is_empty());
        assert!(store
            .insert_entry_if_enabled(true, "raw", "result", "RU", "test", 1.0)
            .unwrap()
            .is_some());
        assert_eq!(store.get_recent(10).unwrap().len(), 1);
    }
    use super::*;

    #[test]
    fn test_humanize_timestamp_converts_legacy_format() {
        // 2026-11-07 is day 20764 since the Unix epoch.
        assert_eq!(
            humanize_timestamp("D+20764 20:07:55"),
            "2026-11-07 20:07:55"
        );
        assert_eq!(humanize_timestamp("D+0 00:00:01"), "1970-01-01 00:00:01");
        // Already human-readable values stay untouched.
        assert_eq!(
            humanize_timestamp("2026-11-07 20:07:55"),
            "2026-11-07 20:07:55"
        );
        assert_eq!(humanize_timestamp("garbage"), "garbage");
    }

    #[test]
    fn test_history_insert_and_search() {
        let store = HistoryStore::open_in_memory().unwrap();
        let id1 = store
            .insert_entry("привет мир", "Привет, мир!", "RU", "code.exe", 1.5)
            .unwrap();
        assert_eq!(id1, 1);

        let items = store.get_recent(10).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].final_text, "Привет, мир!");
        assert_eq!(items[0].target_app, "code.exe");

        let search_res = store.search("мир").unwrap();
        assert_eq!(search_res.len(), 1);

        let empty_search = store.search("несуществующий текст").unwrap();
        assert_eq!(empty_search.len(), 0);
    }

    #[test]
    fn test_history_delete_all() {
        let store = HistoryStore::open_in_memory().unwrap();
        store
            .insert_entry("one", "one", "RU", "a.exe", 1.0)
            .unwrap();
        store
            .insert_entry("two", "two", "RU", "a.exe", 1.0)
            .unwrap();
        assert_eq!(store.get_recent(10).unwrap().len(), 2);
        assert_eq!(store.delete_all().unwrap(), 2);
        assert!(store.get_recent(10).unwrap().is_empty());
    }

    #[test]
    fn test_history_retention_purge() {
        let store = HistoryStore::open_in_memory().unwrap();
        let now_days = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 86_400;

        let insert_with_timestamp = |timestamp: String, text: &str| {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "INSERT INTO history (timestamp, raw_text, final_text, mode, target_app, duration_seconds)
                 VALUES (?1, ?2, ?2, 'RU', 'a.exe', 1.0)",
                params![timestamp, text],
            )
            .unwrap();
        };
        insert_with_timestamp(format!("D+{} 12:00:00", now_days - 31), "old");
        insert_with_timestamp(format!("D+{} 12:00:00", now_days - 29), "recent");

        // 0 means "keep forever".
        assert_eq!(store.count_expired(0).unwrap(), 0);
        assert_eq!(store.count_expired(30).unwrap(), 1);
        assert_eq!(store.purge_older_than(0).unwrap(), 0);
        assert_eq!(store.get_recent(10).unwrap().len(), 2);

        // 30 days removes only the 31-day-old record.
        assert_eq!(store.purge_older_than(30).unwrap(), 1);
        let entries = store.get_recent(10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].final_text, "recent");
    }

    #[test]
    fn test_settings_store() {
        let store = HistoryStore::open_in_memory().unwrap();
        store.set_setting("theme", "dark").unwrap();
        assert_eq!(
            store.get_setting("theme").unwrap(),
            Some("dark".to_string())
        );
        assert_eq!(store.get_setting("unknown").unwrap(), None);
    }

    #[test]
    fn test_settings_batch_is_visible_and_duplicate_key_keeps_last_value() {
        let store = HistoryStore::open_in_memory().unwrap();
        store.set_setting("legacy", "keep").unwrap();

        store
            .set_settings_batch(&[
                ("output_mode", "1".to_string()),
                ("island_scale", "150".to_string()),
                ("wake_word_enabled", "1".to_string()),
                // Duplicate key inside one batch: the last value must win.
                ("output_mode", "0".to_string()),
            ])
            .unwrap();

        // Every entry of the batch is visible afterwards.
        assert_eq!(
            store.get_setting("output_mode").unwrap(),
            Some("0".to_string())
        );
        assert_eq!(
            store.get_setting("island_scale").unwrap(),
            Some("150".to_string())
        );
        assert_eq!(
            store.get_setting("wake_word_enabled").unwrap(),
            Some("1".to_string())
        );
        // Keys outside the batch are untouched.
        assert_eq!(
            store.get_setting("legacy").unwrap(),
            Some("keep".to_string())
        );

        // An empty batch is a no-op, not an error.
        store.set_settings_batch(&[]).unwrap();
        assert_eq!(
            store.get_setting("legacy").unwrap(),
            Some("keep".to_string())
        );
    }

    #[test]
    fn test_settings_batch_rolls_back_on_error() {
        let store = HistoryStore::open_in_memory().unwrap();
        // Force a failure on the second entry so the first one must be rolled
        // back together with it (all-or-nothing).
        {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute_batch(
                "CREATE TRIGGER fail_boom BEFORE INSERT ON settings
                 WHEN NEW.key = 'boom'
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        }

        let result = store.set_settings_batch(&[
            ("first", "1".to_string()),
            ("boom", "x".to_string()),
            ("third", "3".to_string()),
        ]);
        assert!(result.is_err(), "failing entry must error");

        // Nothing from the failed batch may be visible.
        assert_eq!(store.get_setting("first").unwrap(), None);
        assert_eq!(store.get_setting("third").unwrap(), None);
        assert_eq!(store.get_setting("boom").unwrap(), None);
    }
}
