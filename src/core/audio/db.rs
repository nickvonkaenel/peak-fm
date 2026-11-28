use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;

/// Bumped whenever the schema changes shape. Databases with an older version
/// are dropped and rebuilt from scratch - they are pure caches, so losing them
/// only costs a rescan.
const SCHEMA_VERSION: i32 = 1;

pub struct Database {
    conn: Connection,
}

/// (size, mtime_ns) pair used to decide whether a cached row is still valid
/// for the file on disk.
pub type FileValidityKey = (Option<i64>, Option<i64>);

#[derive(Debug)]
pub struct AudioFileRecord {
    pub file_path: String,
    pub file_name: String,
    pub description: Option<String>,
    pub sample_rate: Option<i32>,
    pub channels: Option<i32>,
    /// File size at extraction time; paired with mtime_ns to detect changes.
    pub size: Option<i64>,
    /// File modification time (nanoseconds since epoch) at extraction time.
    pub mtime_ns: Option<i64>,
}

impl Database {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("Failed to open database: {}", e))?;

        let db = Database { conn };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<(), String> {
        let version: i32 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| format!("Failed to read schema version: {}", e))?;

        if version < SCHEMA_VERSION {
            self.conn
                .execute_batch(
                    r#"
                DROP TABLE IF EXISTS audio_files;
                DROP TABLE IF EXISTS db_metadata;
                "#,
                )
                .map_err(|e| format!("Failed to drop outdated schema: {}", e))?;
        }

        self.conn
            .execute_batch(
                r#"
            CREATE TABLE IF NOT EXISTS audio_files (
                id INTEGER PRIMARY KEY,
                file_path TEXT UNIQUE NOT NULL,
                file_name TEXT NOT NULL,
                description TEXT,
                sample_rate INTEGER,
                channels INTEGER,
                size INTEGER,
                mtime_ns INTEGER
            );

            CREATE INDEX IF NOT EXISTS idx_file_path ON audio_files(file_path);

            CREATE TABLE IF NOT EXISTS db_metadata (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
            )
            .map_err(|e| format!("Failed to initialize database schema: {}", e))?;

        self.conn
            .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION))
            .map_err(|e| format!("Failed to set schema version: {}", e))?;

        Ok(())
    }

    pub fn set_pragmas(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -64000;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 268435456;
            "#,
            )
            .map_err(|e| format!("Failed to set database pragmas: {}", e))?;
        Ok(())
    }

    /// Insert or update multiple files. Callers should wrap large batches in a
    /// transaction; a cached prepared statement executed per row is as fast as
    /// multi-row VALUES inside a transaction and has no parameter-count limit.
    pub fn upsert_files_batch(&self, files: &[AudioFileRecord]) -> Result<(), String> {
        if files.is_empty() {
            return Ok(());
        }

        let mut stmt = self
            .conn
            .prepare_cached(
                "INSERT OR REPLACE INTO audio_files
                 (file_path, file_name, description, sample_rate, channels, size, mtime_ns)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| e.to_string())?;

        for file in files {
            stmt.execute(params![
                file.file_path,
                file.file_name,
                file.description,
                file.sample_rate,
                file.channels,
                file.size,
                file.mtime_ns,
            ])
            .map_err(|e| e.to_string())?;
        }

        Ok(())
    }

    /// Load the (size, mtime) validity key for every cached path. Used to
    /// decide which files can skip metadata extraction during a sync.
    pub fn path_index(&self) -> Result<HashMap<String, FileValidityKey>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT file_path, size, mtime_ns FROM audio_files")
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?)))
            })
            .map_err(|e| e.to_string())?;

        let mut index = HashMap::new();
        for row in rows {
            let (path, key) = row.map_err(|e| e.to_string())?;
            index.insert(path, key);
        }
        Ok(index)
    }

    /// Remove cached rows for files that no longer exist on disk.
    pub fn delete_paths(&self, paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }

        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM audio_files WHERE file_path = ?1")
            .map_err(|e| e.to_string())?;

        for path in paths {
            stmt.execute(params![path]).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Clear the completion marker so an interrupted sync is not mistaken for
    /// a complete index on the next load.
    pub fn mark_incomplete(&self) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM db_metadata WHERE key = 'complete'", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn begin_transaction(&self) -> Result<(), String> {
        self.conn
            .execute("BEGIN TRANSACTION", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn commit_transaction(&self) -> Result<(), String> {
        self.conn.execute("COMMIT", []).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn is_complete(&self) -> Result<bool, String> {
        let result: Result<String, _> = self.conn.query_row(
            "SELECT value FROM db_metadata WHERE key = 'complete'",
            [],
            |row| row.get(0),
        );

        match result {
            Ok(value) => Ok(value == "true"),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn mark_complete(&self) -> Result<(), String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs();

        self.conn
            .execute(
                "INSERT OR REPLACE INTO db_metadata (key, value) VALUES ('complete', 'true')",
                [],
            )
            .map_err(|e| e.to_string())?;

        self.conn
            .execute(
                "INSERT OR REPLACE INTO db_metadata (key, value) VALUES ('completed_at', ?1)",
                params![now.to_string()],
            )
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    pub fn get_all_files(&self) -> Result<Vec<AudioFileRecord>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT file_path, file_name, description, sample_rate, channels, size, mtime_ns
             FROM audio_files",
            )
            .map_err(|e| e.to_string())?;

        let files = stmt
            .query_map([], |row| {
                Ok(AudioFileRecord {
                    file_path: row.get(0)?,
                    file_name: row.get(1)?,
                    description: row.get(2)?,
                    sample_rate: row.get(3)?,
                    channels: row.get(4)?,
                    size: row.get(5)?,
                    mtime_ns: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;

        // Pre-allocate with reasonable starting capacity
        let mut result = Vec::with_capacity(10000);
        for file in files {
            result.push(file.map_err(|e| e.to_string())?);
        }

        Ok(result)
    }

    pub fn get_all_files_with_descriptions(
        &self,
    ) -> Result<Vec<(AudioFileRecord, Option<String>)>, String> {
        // Simple query from single table - description is already in the record
        let files = self.get_all_files()?;
        let result = files
            .into_iter()
            .map(|f| {
                let desc = f.description.clone();
                (f, desc)
            })
            .collect();
        Ok(result)
    }

    pub fn get_files_batch(&self, limit: i64, after: &str) -> Result<Vec<AudioFileRecord>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT file_path, file_name, description, sample_rate, channels, size, mtime_ns
             FROM audio_files
             WHERE file_path > ?2
             ORDER BY file_path
             LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;

        let files = stmt
            .query_map(params![limit, after], |row| {
                Ok(AudioFileRecord {
                    file_path: row.get(0)?,
                    file_name: row.get(1)?,
                    description: row.get(2)?,
                    sample_rate: row.get(3)?,
                    channels: row.get(4)?,
                    size: row.get(5)?,
                    mtime_ns: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;

        // Pre-allocate with the limit size (max we'll get)
        let mut result = Vec::with_capacity(limit as usize);
        for file in files {
            result.push(file.map_err(|e| e.to_string())?);
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(path: &str, description: Option<&str>, size: i64, mtime_ns: i64) -> AudioFileRecord {
        AudioFileRecord {
            file_path: path.to_string(),
            file_name: path.to_string(),
            description: description.map(str::to_string),
            sample_rate: Some(48_000),
            channels: Some(2),
            size: Some(size),
            mtime_ns: Some(mtime_ns),
        }
    }

    #[test]
    fn batch_upsert_round_trips_records_without_exposing_database_ids() {
        let temp_dir = tempfile::tempdir().expect("create temp directory");
        let db = Database::open(temp_dir.path().join("audio.db")).expect("open database");
        let records = vec![
            record("b.wav", Some("second"), 100, 1),
            record("a.wav", None, 200, 2),
        ];

        db.upsert_files_batch(&records).expect("insert records");

        let loaded = db.get_files_batch(10, "").expect("load records");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].file_path, "a.wav");
        assert_eq!(loaded[0].sample_rate, Some(48_000));
        assert_eq!(loaded[0].size, Some(200));
        assert_eq!(loaded[1].file_path, "b.wav");
        assert_eq!(loaded[1].description.as_deref(), Some("second"));
    }

    #[test]
    fn upsert_replaces_existing_rows_instead_of_duplicating() {
        let temp_dir = tempfile::tempdir().expect("create temp directory");
        let db = Database::open(temp_dir.path().join("audio.db")).expect("open database");

        db.upsert_files_batch(&[record("a.wav", None, 100, 1)])
            .expect("insert record");
        db.upsert_files_batch(&[record("a.wav", Some("updated"), 150, 2)])
            .expect("update record");

        let loaded = db.get_files_batch(10, "").expect("load records");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].description.as_deref(), Some("updated"));
        assert_eq!(loaded[0].size, Some(150));
        assert_eq!(loaded[0].mtime_ns, Some(2));
    }

    #[test]
    fn path_index_and_delete_support_incremental_sync() {
        let temp_dir = tempfile::tempdir().expect("create temp directory");
        let db = Database::open(temp_dir.path().join("audio.db")).expect("open database");

        db.upsert_files_batch(&[
            record("keep.wav", None, 100, 1),
            record("stale.wav", None, 200, 2),
        ])
        .expect("insert records");

        let index = db.path_index().expect("load path index");
        assert_eq!(index.len(), 2);
        assert_eq!(index.get("keep.wav"), Some(&(Some(100), Some(1))));

        db.delete_paths(&["stale.wav".to_string()])
            .expect("delete stale path");
        let index = db.path_index().expect("reload path index");
        assert_eq!(index.len(), 1);
        assert!(index.contains_key("keep.wav"));
    }

    #[test]
    fn mark_incomplete_clears_completion_marker() {
        let temp_dir = tempfile::tempdir().expect("create temp directory");
        let db = Database::open(temp_dir.path().join("audio.db")).expect("open database");

        db.mark_complete().expect("mark database complete");
        assert!(db.is_complete().expect("read completion marker"));

        db.mark_incomplete().expect("mark database incomplete");
        assert!(!db.is_complete().expect("read completion marker"));
    }

    #[test]
    fn outdated_schema_version_drops_and_recreates_tables() {
        let temp_dir = tempfile::tempdir().expect("create temp directory");
        let db_path = temp_dir.path().join("audio.db");

        {
            let db = Database::open(&db_path).expect("open database");
            db.upsert_files_batch(&[record("a.wav", None, 100, 1)])
                .expect("insert record");
            db.mark_complete().expect("mark complete");
            // Simulate an older schema so the next open must migrate.
            db.conn
                .execute_batch("PRAGMA user_version = 0")
                .expect("reset schema version");
        }

        let db = Database::open(&db_path).expect("reopen database");
        assert!(db.get_all_files().expect("load files").is_empty());
        assert!(!db.is_complete().expect("read completion marker"));
    }
}
