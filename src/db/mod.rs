use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SharePermission {
    Ro,
    Rw,
}

impl SharePermission {
    pub fn as_str(&self) -> &'static str {
        match self {
            SharePermission::Ro => "ro",
            SharePermission::Rw => "rw",
        }
    }

    pub fn from_db(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ro" => Some(SharePermission::Ro),
            "rw" => Some(SharePermission::Rw),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedFolderRecord {
    pub slug: String,
    pub display_name: String,
    pub created_by: String,
    pub created_at: i64,
    pub permission: Option<SharePermission>,
}

pub fn is_valid_share_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn normalize_canon_path(path: &str) -> String {
    path.trim_start_matches('/')
        .trim_start_matches("dav/")
        .trim_matches('/')
        .to_string()
}

fn escape_like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len());
    for ch in prefix.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineJobRecord {
    pub id: i64,
    pub pipeline_id: String,
    pub user_id: String,
    pub source_path: String,
    pub file_name: String,
    pub sha256: String,
    pub status: String,
    pub attempts: i64,
    pub max_attempts: i64,
    pub next_run_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: i64,
    pub user_id: String,
    pub storage_path: String,
    pub file_name: String,
    pub file_size: i64,
    pub sha256: String,
    pub mime_type: String,
    pub source: Option<String>,
    pub original_path: Option<String>,
    pub created_at: i64,
    pub mtime: i64,
    pub analysis_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareRecord {
    pub id: String,
    pub token: String,
    pub user_id: String,
    pub storage_path: String,
    pub fuxico_slug: String,
    pub fuxico_url: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub id: i64,
    pub storage_path: String,
    pub file_name: String,
    pub file_size: i64,
    pub sha256: String,
    pub mime_type: String,
    pub snippet: String,
    pub score: f64,
    pub match_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictRecord {
    pub id: i64,
    pub user_id: String,
    pub path: String,
    pub winner_sha256: String,
    pub loser_sha256: String,
    pub winner_declared_mtime: i64,
    pub loser_declared_mtime: i64,
    pub winner_arrived_at: i64,
    pub loser_arrived_at: i64,
    pub loser_storage_path: String,
    pub device_id: Option<String>,
    pub status: String,
    pub created_at: i64,
}

/// Apagar em todos (#67): marca que impede ressurreição offline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TombstoneRecord {
    pub user_id: String,
    pub path: String,
    pub sha256: Option<String>,
    pub deleted_at: i64,
    pub expires_at: i64,
    pub device_id: Option<String>,
}

/// (sha256, declared_mtime, arrived_at, mtime) — #60.
pub type FileSyncMeta = (String, Option<i64>, Option<i64>, i64);

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn init(path: &Path) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;

        // Modo WAL e pragmas recomendados
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             
             CREATE TABLE IF NOT EXISTS files (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 user_id TEXT NOT NULL,
                 storage_path TEXT NOT NULL UNIQUE,
                 file_name TEXT NOT NULL,
                 file_size INTEGER NOT NULL,
                 sha256 TEXT NOT NULL,
                 mime_type TEXT NOT NULL,
                 source TEXT,
                 original_path TEXT,
                 created_at INTEGER NOT NULL,
                 mtime INTEGER NOT NULL,
                 analysis_status TEXT NOT NULL DEFAULT 'pending'
             );
             
             CREATE INDEX IF NOT EXISTS idx_files_sha256 ON files(sha256);
             CREATE INDEX IF NOT EXISTS idx_files_path ON files(storage_path);
             CREATE INDEX IF NOT EXISTS idx_files_source ON files(source);

             CREATE TABLE IF NOT EXISTS shares (
                 id TEXT PRIMARY KEY,
                 token TEXT NOT NULL UNIQUE,
                 user_id TEXT NOT NULL,
                 storage_path TEXT NOT NULL,
                 fuxico_slug TEXT NOT NULL,
                 fuxico_url TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NULL,
                 status TEXT NOT NULL DEFAULT 'active'
             );

             CREATE INDEX IF NOT EXISTS idx_shares_token ON shares(token);
             CREATE INDEX IF NOT EXISTS idx_shares_storage_path ON shares(storage_path);
             CREATE INDEX IF NOT EXISTS idx_shares_fuxico_slug ON shares(fuxico_slug);

             CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
                 file_id UNINDEXED,
                 storage_path UNINDEXED,
                 file_name,
                 body,
                 tokenize = 'unicode61 remove_diacritics 2'
             );

             CREATE TABLE IF NOT EXISTS files_vec (
                 file_id INTEGER PRIMARY KEY,
                 storage_path TEXT NOT NULL,
                 embedding BLOB NOT NULL,
                 created_at INTEGER NOT NULL,
                 FOREIGN KEY(file_id) REFERENCES files(id) ON DELETE CASCADE
             );

             CREATE INDEX IF NOT EXISTS idx_files_vec_path ON files_vec(storage_path);

             CREATE TABLE IF NOT EXISTS shared_folders (
                 slug TEXT PRIMARY KEY,
                 display_name TEXT NOT NULL,
                 created_by TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS shared_folder_acls (
                 slug TEXT NOT NULL,
                 subject_type TEXT NOT NULL CHECK(subject_type IN ('user', 'group')),
                 subject_id TEXT NOT NULL,
                 permission TEXT NOT NULL CHECK(permission IN ('ro', 'rw')),
                 PRIMARY KEY (slug, subject_type, subject_id),
                 FOREIGN KEY (slug) REFERENCES shared_folders(slug) ON DELETE CASCADE
             );

             CREATE TABLE IF NOT EXISTS pipeline_jobs (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 pipeline_id TEXT NOT NULL,
                 user_id TEXT NOT NULL,
                 source_path TEXT NOT NULL,
                 file_name TEXT NOT NULL,
                 sha256 TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'pending',
                 attempts INTEGER NOT NULL DEFAULT 0,
                 max_attempts INTEGER NOT NULL DEFAULT 5,
                 next_run_at INTEGER NOT NULL,
                 last_error TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_pipeline_jobs_status_next
                 ON pipeline_jobs(status, next_run_at);

             CREATE TABLE IF NOT EXISTS service_tokens (
                 id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 scope TEXT NOT NULL,
                 groups TEXT NOT NULL DEFAULT '',
                 token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 revoked INTEGER NOT NULL DEFAULT 0
             );

             CREATE INDEX IF NOT EXISTS idx_service_tokens_hash
                 ON service_tokens(token_hash);
             CREATE INDEX IF NOT EXISTS idx_service_tokens_user
                 ON service_tokens(user_id);

             CREATE TABLE IF NOT EXISTS service_token_audit (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 token_id TEXT NOT NULL,
                 route TEXT NOT NULL,
                 target TEXT,
                 created_at INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_service_token_audit_token
                 ON service_token_audit(token_id);

             CREATE TABLE IF NOT EXISTS pinned_folders (
                 user_id TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 path TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (user_id, device_id, path)
             );

             CREATE TABLE IF NOT EXISTS conflicts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 user_id TEXT NOT NULL,
                 path TEXT NOT NULL,
                 winner_sha256 TEXT NOT NULL,
                 loser_sha256 TEXT NOT NULL,
                 winner_declared_mtime INTEGER NOT NULL,
                 loser_declared_mtime INTEGER NOT NULL,
                 winner_arrived_at INTEGER NOT NULL,
                 loser_arrived_at INTEGER NOT NULL,
                 loser_storage_path TEXT NOT NULL,
                 device_id TEXT,
                 status TEXT NOT NULL DEFAULT 'pending',
                 created_at INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_conflicts_user_status
                 ON conflicts(user_id, status);

             CREATE TABLE IF NOT EXISTS tombstones (
                 user_id TEXT NOT NULL,
                 path TEXT NOT NULL,
                 sha256 TEXT,
                 deleted_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 device_id TEXT,
                 PRIMARY KEY (user_id, path)
             );

             CREATE TABLE IF NOT EXISTS tombstone_acks (
                 user_id TEXT NOT NULL,
                 path TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 acked_at INTEGER NOT NULL,
                 PRIMARY KEY (user_id, path, device_id)
             );

             CREATE TABLE IF NOT EXISTS favorites (
                 user_id TEXT NOT NULL,
                 path TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (user_id, path)
             );

             CREATE TABLE IF NOT EXISTS device_settings (
                 user_id TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 retention_days INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (user_id, device_id)
             );",
        )?;

        // Recupera jobs que ficaram em 'processing' se o processo foi encerrado no meio
        let _ = conn.execute(
            "UPDATE pipeline_jobs SET status = 'pending' WHERE status = 'processing'",
            [],
        );

        // Migrações seguras e idempotentes para bases já existentes
        let _ = conn.execute("ALTER TABLE files ADD COLUMN source TEXT", []);
        let _ = conn.execute("ALTER TABLE files ADD COLUMN original_path TEXT", []);
        // Conflito no servidor (#60): edição declarada x chegada.
        let _ = conn.execute("ALTER TABLE files ADD COLUMN declared_mtime INTEGER", []);
        let _ = conn.execute("ALTER TABLE files ADD COLUMN arrived_at INTEGER", []);
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_files_source ON files(source)",
            [],
        );

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn record_file(
        &self,
        user_id: &str,
        storage_path: &str,
        file_name: &str,
        file_size: i64,
        sha256: &str,
        mime_type: &str,
    ) -> Result<(), rusqlite::Error> {
        self.record_file_with_metadata(
            user_id,
            storage_path,
            file_name,
            file_size,
            sha256,
            mime_type,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_file_with_metadata(
        &self,
        user_id: &str,
        storage_path: &str,
        file_name: &str,
        file_size: i64,
        sha256: &str,
        mime_type: &str,
        source: Option<&str>,
        original_path: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO files (user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, 'pending')
             ON CONFLICT(storage_path) DO UPDATE SET
                 file_size = excluded.file_size,
                 sha256 = excluded.sha256,
                 mime_type = excluded.mime_type,
                 source = COALESCE(excluded.source, files.source),
                 original_path = COALESCE(excluded.original_path, files.original_path),
                 mtime = excluded.mtime",
            params![
                user_id,
                storage_path,
                file_name,
                file_size,
                sha256,
                mime_type,
                source,
                original_path,
                now
            ],
        )?;

        Ok(())
    }

    pub fn get_file_by_hash(&self, hash: &str) -> Result<Option<FileRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status
             FROM files WHERE sha256 = ?1 LIMIT 1",
        )?;

        let mut rows = stmt.query(params![hash])?;
        if let Some(row) = rows.next()? {
            Ok(Some(FileRecord {
                id: row.get(0)?,
                user_id: row.get(1)?,
                storage_path: row.get(2)?,
                file_name: row.get(3)?,
                file_size: row.get(4)?,
                sha256: row.get(5)?,
                mime_type: row.get(6)?,
                source: row.get(7)?,
                original_path: row.get(8)?,
                created_at: row.get(9)?,
                mtime: row.get(10)?,
                analysis_status: row.get(11)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn get_accessible_file_by_hash(
        &self,
        hash: &str,
        user_id: &str,
        accessible_slugs: &[String],
    ) -> Result<Option<FileRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status
             FROM files WHERE sha256 = ?1",
        )?;

        let rows = stmt.query_map(params![hash], |row| {
            Ok(FileRecord {
                id: row.get(0)?,
                user_id: row.get(1)?,
                storage_path: row.get(2)?,
                file_name: row.get(3)?,
                file_size: row.get(4)?,
                sha256: row.get(5)?,
                mime_type: row.get(6)?,
                source: row.get(7)?,
                original_path: row.get(8)?,
                created_at: row.get(9)?,
                mtime: row.get(10)?,
                analysis_status: row.get(11)?,
            })
        })?;

        for row in rows {
            let rec = row?;
            if Self::is_storage_path_accessible(&rec.storage_path, user_id, accessible_slugs) {
                return Ok(Some(rec));
            }
        }
        Ok(None)
    }

    pub fn rename_file(
        &self,
        from_path: &str,
        to_path: &str,
        new_file_name: &str,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE files SET storage_path = ?1, file_name = ?2 WHERE storage_path = ?3",
            params![to_path, new_file_name, from_path],
        )?;
        Ok(())
    }

    pub fn rename_path_or_prefix(
        &self,
        from_canon: &str,
        to_canon: &str,
    ) -> Result<Vec<ShareRecord>, rusqlite::Error> {
        let from_clean = normalize_canon_path(from_canon);
        let to_clean = normalize_canon_path(to_canon);
        let from_like = format!("{}/%", escape_like_prefix(&from_clean));
        let new_file_name = Path::new(&to_clean)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| to_clean.clone());

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let affected_shares = Self::query_shares_by_prefix_tx(&tx, &from_clean, &from_like)?;

        tx.execute(
            "UPDATE files SET storage_path = ?1, file_name = ?2 WHERE storage_path = ?3",
            params![to_clean, new_file_name, from_clean],
        )?;
        tx.execute(
            "UPDATE files
             SET storage_path = ?2 || substr(storage_path, length(?1) + 1)
             WHERE storage_path LIKE ?3 ESCAPE '\\'",
            params![from_clean, to_clean, from_like],
        )?;

        tx.execute(
            "UPDATE files_fts SET storage_path = ?1, file_name = ?2 WHERE storage_path = ?3",
            params![to_clean, new_file_name, from_clean],
        )?;
        tx.execute(
            "UPDATE files_fts
             SET storage_path = ?2 || substr(storage_path, length(?1) + 1)
             WHERE storage_path LIKE ?3 ESCAPE '\\'",
            params![from_clean, to_clean, from_like],
        )?;

        tx.execute(
            "UPDATE files_vec SET storage_path = ?1 WHERE storage_path = ?2",
            params![to_clean, from_clean],
        )?;
        tx.execute(
            "UPDATE files_vec
             SET storage_path = ?2 || substr(storage_path, length(?1) + 1)
             WHERE storage_path LIKE ?3 ESCAPE '\\'",
            params![from_clean, to_clean, from_like],
        )?;

        tx.commit()?;
        Ok(affected_shares)
    }

    pub fn remove_path_or_prefix(
        &self,
        target_canon: &str,
    ) -> Result<Vec<ShareRecord>, rusqlite::Error> {
        let target_clean = normalize_canon_path(target_canon);
        let target_like = format!("{}/%", escape_like_prefix(&target_clean));

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let affected_shares = Self::query_shares_by_prefix_tx(&tx, &target_clean, &target_like)?;

        tx.execute(
            "DELETE FROM files_fts WHERE storage_path = ?1 OR storage_path LIKE ?2 ESCAPE '\\'",
            params![target_clean, target_like],
        )?;
        tx.execute(
            "DELETE FROM files_vec WHERE storage_path = ?1 OR storage_path LIKE ?2 ESCAPE '\\'",
            params![target_clean, target_like],
        )?;
        tx.execute(
            "DELETE FROM files WHERE storage_path = ?1 OR storage_path LIKE ?2 ESCAPE '\\'",
            params![target_clean, target_like],
        )?;

        tx.commit()?;
        Ok(affected_shares)
    }

    fn query_shares_by_prefix_tx(
        tx: &rusqlite::Transaction<'_>,
        clean: &str,
        like_pattern: &str,
    ) -> Result<Vec<ShareRecord>, rusqlite::Error> {
        let with_slash = format!("/{}", clean);
        let with_slash_like = format!("/{}", like_pattern);
        let mut stmt = tx.prepare(
            "SELECT id, token, user_id, storage_path, fuxico_slug, fuxico_url, created_at, expires_at, status
             FROM shares
             WHERE status = 'active'
               AND (storage_path = ?1 OR storage_path = ?2
                    OR storage_path LIKE ?3 ESCAPE '\\'
                    OR storage_path LIKE ?4 ESCAPE '\\')",
        )?;
        let rows = stmt.query_map(
            params![clean, with_slash, like_pattern, with_slash_like],
            |row| {
                Ok(ShareRecord {
                    id: row.get(0)?,
                    token: row.get(1)?,
                    user_id: row.get(2)?,
                    storage_path: row.get(3)?,
                    fuxico_slug: row.get(4)?,
                    fuxico_url: row.get(5)?,
                    created_at: row.get(6)?,
                    expires_at: row.get(7)?,
                    status: row.get(8)?,
                })
            },
        )?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    pub fn create_shared_folder(
        &self,
        slug: &str,
        display_name: &str,
        created_by: &str,
    ) -> Result<SharedFolderRecord, rusqlite::Error> {
        if !is_valid_share_slug(slug) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "slug inválido: {slug}"
            )));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO shared_folders (slug, display_name, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![slug, display_name, created_by, now],
        )?;
        tx.execute(
            "INSERT INTO shared_folder_acls (slug, subject_type, subject_id, permission)
             VALUES (?1, 'user', ?2, 'rw')
             ON CONFLICT(slug, subject_type, subject_id) DO UPDATE SET permission = 'rw'",
            params![slug, created_by],
        )?;
        tx.commit()?;
        Ok(SharedFolderRecord {
            slug: slug.to_string(),
            display_name: display_name.to_string(),
            created_by: created_by.to_string(),
            created_at: now,
            permission: Some(SharePermission::Rw),
        })
    }

    pub fn grant_shared_folder_access(
        &self,
        slug: &str,
        subject_type: &str,
        subject_id: &str,
        permission: SharePermission,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO shared_folder_acls (slug, subject_type, subject_id, permission)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(slug, subject_type, subject_id) DO UPDATE SET permission = excluded.permission",
            params![slug, subject_type, subject_id, permission.as_str()],
        )?;
        Ok(())
    }

    pub fn revoke_shared_folder_access(
        &self,
        slug: &str,
        subject_type: &str,
        subject_id: &str,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM shared_folder_acls
             WHERE slug = ?1 AND subject_type = ?2 AND subject_id = ?3",
            params![slug, subject_type, subject_id],
        )?;
        Ok(())
    }

    pub fn list_accessible_shared_folders(
        &self,
        user_id: &str,
        groups: &[String],
    ) -> Result<Vec<SharedFolderRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sf.slug, sf.display_name, sf.created_by, sf.created_at, acl.subject_type, acl.subject_id, acl.permission
             FROM shared_folders sf
             JOIN shared_folder_acls acl ON acl.slug = sf.slug
             ORDER BY sf.slug ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;

        let mut map: std::collections::BTreeMap<String, SharedFolderRecord> =
            std::collections::BTreeMap::new();
        for r in rows {
            let (slug, display_name, created_by, created_at, subj_type, subj_id, perm_raw) = r?;
            let matches = (subj_type == "user" && subj_id == user_id)
                || (subj_type == "group" && groups.iter().any(|g| g == &subj_id));
            if !matches {
                continue;
            }
            let Some(perm) = SharePermission::from_db(&perm_raw) else {
                continue;
            };
            map.entry(slug.clone())
                .and_modify(|entry| {
                    if perm == SharePermission::Rw {
                        entry.permission = Some(SharePermission::Rw);
                    }
                })
                .or_insert(SharedFolderRecord {
                    slug,
                    display_name,
                    created_by,
                    created_at,
                    permission: Some(perm),
                });
        }
        Ok(map.into_values().collect())
    }

    pub fn resolve_shared_folder_permission(
        &self,
        slug: &str,
        user_id: &str,
        groups: &[String],
    ) -> Result<Option<SharePermission>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT subject_type, subject_id, permission
             FROM shared_folder_acls
             WHERE slug = ?1",
        )?;
        let rows = stmt.query_map(params![slug], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut effective: Option<SharePermission> = None;
        for r in rows {
            let (subj_type, subj_id, perm_raw) = r?;
            let matches = (subj_type == "user" && subj_id == user_id)
                || (subj_type == "group" && groups.iter().any(|g| g == &subj_id));
            if !matches {
                continue;
            }
            match SharePermission::from_db(&perm_raw) {
                Some(SharePermission::Rw) => return Ok(Some(SharePermission::Rw)),
                Some(SharePermission::Ro) => effective = Some(SharePermission::Ro),
                None => {}
            }
        }
        Ok(effective)
    }

    pub fn remove_file_by_path(&self, storage_path: &str) -> Result<(), rusqlite::Error> {
        let clean = storage_path.trim_start_matches('/');
        let with_slash = format!("/{}", clean);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM files WHERE storage_path = ?1 OR storage_path = ?2",
            params![clean, with_slash],
        )?;
        Ok(())
    }

    pub fn get_file_by_storage_path(
        &self,
        storage_path: &str,
    ) -> Result<Option<FileRecord>, rusqlite::Error> {
        let clean = normalize_canon_path(storage_path);
        let with_slash = format!("/{}", clean);
        let with_dav = format!("/dav/{}", clean);
        let dav_no_slash = format!("dav/{}", clean);
        let default_user_path = format!("users/default/{}", clean);
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status
             FROM files
             WHERE storage_path = ?1 OR storage_path = ?2 OR storage_path = ?3 OR storage_path = ?4 OR storage_path = ?5
             LIMIT 1",
        )?;

        let mut rows = stmt.query(params![
            clean,
            with_slash,
            with_dav,
            dav_no_slash,
            default_user_path
        ])?;
        if let Some(row) = rows.next()? {
            Ok(Some(FileRecord {
                id: row.get(0)?,
                user_id: row.get(1)?,
                storage_path: row.get(2)?,
                file_name: row.get(3)?,
                file_size: row.get(4)?,
                sha256: row.get(5)?,
                mime_type: row.get(6)?,
                source: row.get(7)?,
                original_path: row.get(8)?,
                created_at: row.get(9)?,
                mtime: row.get(10)?,
                analysis_status: row.get(11)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn create_share(&self, share: &ShareRecord) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO shares (id, token, user_id, storage_path, fuxico_slug, fuxico_url, created_at, expires_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                share.id,
                share.token,
                share.user_id,
                share.storage_path,
                share.fuxico_slug,
                share.fuxico_url,
                share.created_at,
                share.expires_at,
                share.status
            ],
        )?;
        Ok(())
    }

    pub fn get_share_by_token(&self, token: &str) -> Result<Option<ShareRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, token, user_id, storage_path, fuxico_slug, fuxico_url, created_at, expires_at, status
             FROM shares WHERE token = ?1 LIMIT 1",
        )?;

        let mut rows = stmt.query(params![token])?;
        if let Some(row) = rows.next()? {
            Ok(Some(ShareRecord {
                id: row.get(0)?,
                token: row.get(1)?,
                user_id: row.get(2)?,
                storage_path: row.get(3)?,
                fuxico_slug: row.get(4)?,
                fuxico_url: row.get(5)?,
                created_at: row.get(6)?,
                expires_at: row.get(7)?,
                status: row.get(8)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn revoke_share(&self, token: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE shares SET status = 'revoked' WHERE token = ?1",
            params![token],
        )?;
        Ok(())
    }

    pub fn get_shares_by_storage_path(
        &self,
        storage_path: &str,
    ) -> Result<Vec<ShareRecord>, rusqlite::Error> {
        let clean = storage_path.trim_start_matches('/');
        let with_slash = format!("/{}", clean);
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, token, user_id, storage_path, fuxico_slug, fuxico_url, created_at, expires_at, status
             FROM shares WHERE (storage_path = ?1 OR storage_path = ?2) AND status = 'active'",
        )?;

        let rows = stmt.query_map(params![clean, with_slash], |row| {
            Ok(ShareRecord {
                id: row.get(0)?,
                token: row.get(1)?,
                user_id: row.get(2)?,
                storage_path: row.get(3)?,
                fuxico_slug: row.get(4)?,
                fuxico_url: row.get(5)?,
                created_at: row.get(6)?,
                expires_at: row.get(7)?,
                status: row.get(8)?,
            })
        })?;

        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    pub fn index_file_content(
        &self,
        file_id: i64,
        storage_path: &str,
        file_name: &str,
        body: &str,
    ) -> Result<(), rusqlite::Error> {
        let clean = storage_path.trim_start_matches('/');
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM files_fts WHERE file_id = ?1", params![file_id])?;
        conn.execute(
            "INSERT INTO files_fts (file_id, storage_path, file_name, body) VALUES (?1, ?2, ?3, ?4)",
            params![file_id, clean, file_name, body],
        )?;
        conn.execute(
            "UPDATE files SET analysis_status = 'indexed' WHERE id = ?1",
            params![file_id],
        )?;
        Ok(())
    }

    pub fn remove_fts_by_path(&self, storage_path: &str) -> Result<(), rusqlite::Error> {
        let clean = storage_path.trim_start_matches('/');
        let with_slash = format!("/{}", clean);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM files_fts WHERE storage_path = ?1 OR storage_path = ?2",
            params![clean, with_slash],
        )?;
        Ok(())
    }

    pub fn search_fts(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
    ) -> Result<(usize, Vec<SearchResult>), rusqlite::Error> {
        let clean_query = query.trim();
        if clean_query.is_empty() {
            return Ok((0, Vec::new()));
        }

        // Sanitização de consulta FTS5 para evitar erros de sintaxe
        let fts_query = clean_query
            .split_whitespace()
            .map(|w| {
                let sanitized: String = w
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if sanitized.is_empty() {
                    String::new()
                } else {
                    format!("\"{}\"", sanitized)
                }
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        if fts_query.is_empty() {
            return Ok((0, Vec::new()));
        }

        let conn = self.conn.lock().unwrap();
        let total: usize = conn
            .query_row(
                "SELECT COUNT(*) FROM files_fts WHERE files_fts MATCH ?1",
                params![&fts_query],
                |row| row.get(0),
            )
            .unwrap_or(0);

        let mut stmt = conn.prepare(
            "SELECT f.id, f.storage_path, f.file_name, f.file_size, f.sha256, f.mime_type,
                    snippet(files_fts, -1, '<b>', '</b>', '...', 15),
                    bm25(files_fts)
             FROM files_fts
             JOIN files f ON f.id = files_fts.file_id
             WHERE files_fts MATCH ?1
             ORDER BY bm25(files_fts)
             LIMIT ?2 OFFSET ?3",
        )?;

        let rows = stmt.query_map(params![&fts_query, limit as i64, offset as i64], |row| {
            let raw_path: String = row.get(1)?;
            let clean_path = raw_path.trim_start_matches('/').to_string();
            Ok(SearchResult {
                id: row.get(0)?,
                storage_path: clean_path,
                file_name: row.get(2)?,
                file_size: row.get(3)?,
                sha256: row.get(4)?,
                mime_type: row.get(5)?,
                snippet: row.get(6)?,
                score: row.get(7)?,
                match_type: "text".to_string(),
            })
        })?;

        let mut results = Vec::new();
        for r in rows {
            results.push(r?);
        }

        Ok((total, results))
    }

    pub fn get_file_by_id(&self, file_id: i64) -> Result<Option<FileRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status
             FROM files WHERE id = ?1 LIMIT 1",
        )?;

        let mut rows = stmt.query(params![file_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(FileRecord {
                id: row.get(0)?,
                user_id: row.get(1)?,
                storage_path: row.get(2)?,
                file_name: row.get(3)?,
                file_size: row.get(4)?,
                sha256: row.get(5)?,
                mime_type: row.get(6)?,
                source: row.get(7)?,
                original_path: row.get(8)?,
                created_at: row.get(9)?,
                mtime: row.get(10)?,
                analysis_status: row.get(11)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn get_sources(&self) -> Result<Vec<String>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT source FROM files WHERE source IS NOT NULL AND source != '' ORDER BY source ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        let mut sources = Vec::new();
        for s in rows {
            sources.push(s?);
        }
        Ok(sources)
    }

    pub fn get_files_by_source(&self, source: &str) -> Result<Vec<FileRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status
             FROM files WHERE source = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![source], |row| {
            Ok(FileRecord {
                id: row.get(0)?,
                user_id: row.get(1)?,
                storage_path: row.get(2)?,
                file_name: row.get(3)?,
                file_size: row.get(4)?,
                sha256: row.get(5)?,
                mime_type: row.get(6)?,
                source: row.get(7)?,
                original_path: row.get(8)?,
                created_at: row.get(9)?,
                mtime: row.get(10)?,
                analysis_status: row.get(11)?,
            })
        })?;
        let mut files = Vec::new();
        for f in rows {
            files.push(f?);
        }
        Ok(files)
    }

    pub fn index_image_vector(
        &self,
        file_id: i64,
        storage_path: &str,
        embedding: &[f32],
    ) -> Result<(), rusqlite::Error> {
        let clean = storage_path.trim_start_matches('/');
        let mut blob = Vec::with_capacity(embedding.len() * 4);
        for val in embedding {
            blob.extend_from_slice(&val.to_le_bytes());
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO files_vec (file_id, storage_path, embedding, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(file_id) DO UPDATE SET
                 storage_path = excluded.storage_path,
                 embedding = excluded.embedding",
            params![file_id, clean, blob, now],
        )?;

        conn.execute(
            "UPDATE files SET analysis_status = 'indexed' WHERE id = ?1",
            params![file_id],
        )?;

        Ok(())
    }

    pub fn remove_vec_by_path(&self, storage_path: &str) -> Result<(), rusqlite::Error> {
        let clean = storage_path.trim_start_matches('/');
        let with_slash = format!("/{}", clean);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM files_vec WHERE storage_path = ?1 OR storage_path = ?2",
            params![clean, with_slash],
        )?;
        Ok(())
    }

    pub fn search_vec(
        &self,
        query_vec: &[f32],
        limit: usize,
    ) -> Result<Vec<(i64, f64)>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT file_id, embedding FROM files_vec")?;
        let rows = stmt.query_map([], |row| {
            let file_id: i64 = row.get(0)?;
            let blob: Vec<u8> = row.get(1)?;
            Ok((file_id, blob))
        })?;

        let mut matches = Vec::new();
        for r in rows {
            let (file_id, blob) = r?;
            if blob.len() % 4 != 0 {
                continue;
            }
            let dim = blob.len() / 4;
            let check_dim = dim.min(query_vec.len());
            let mut dot_product = 0.0f32;
            for i in 0..check_dim {
                let bytes = [
                    blob[i * 4],
                    blob[i * 4 + 1],
                    blob[i * 4 + 2],
                    blob[i * 4 + 3],
                ];
                let val = f32::from_le_bytes(bytes);
                dot_product += query_vec[i] * val;
            }

            if dot_product > 0.15 {
                matches.push((file_id, dot_product as f64));
            }
        }

        matches.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        if matches.len() > limit {
            matches.truncate(limit);
        }

        Ok(matches)
    }

    pub fn is_storage_path_accessible(
        storage_path: &str,
        user_id: &str,
        accessible_slugs: &[String],
    ) -> bool {
        let clean = normalize_canon_path(storage_path);
        let user_prefix = format!("users/{}/", user_id);
        if clean.starts_with(&user_prefix) {
            return true;
        }
        if let Some(rest) = clean.strip_prefix("shared/") {
            if let Some((slug, _)) = rest.split_once('/') {
                return accessible_slugs.iter().any(|s| s == slug);
            }
            return accessible_slugs.iter().any(|s| s == rest);
        }
        false
    }

    pub fn enqueue_pipeline_job(
        &self,
        pipeline_id: &str,
        user_id: &str,
        source_path: &str,
        file_name: &str,
        sha256: &str,
        max_attempts: i64,
    ) -> Result<i64, rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM pipeline_jobs
                 WHERE pipeline_id = ?1 AND source_path = ?2 AND sha256 = ?3
                   AND status IN ('pending', 'processing')
                 LIMIT 1",
                params![pipeline_id, source_path, sha256],
                |row| row.get(0),
            )
            .ok();
        if let Some(id) = existing {
            return Ok(id);
        }
        conn.execute(
            "INSERT INTO pipeline_jobs
             (pipeline_id, user_id, source_path, file_name, sha256, status, attempts, max_attempts, next_run_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, ?7, ?7, ?7)",
            params![
                pipeline_id,
                user_id,
                source_path,
                file_name,
                sha256,
                max_attempts.max(1),
                now
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// #64: agenda o gatilho debounce de uma (regra, usuária). Se já
    /// houver job pendente, empurra `next_run_at` para
    /// `now_ms + delay_ms` (o silêncio reinicia) em vez de criar
    /// outro; job em execução não é reagendado — alteração durante a
    /// montagem gera um job novo. Devolve o id do job pendente.
    #[allow(clippy::too_many_arguments)]
    pub fn schedule_debounced_pipeline_job(
        &self,
        pipeline_id: &str,
        user_id: &str,
        source_path: &str,
        file_name: &str,
        max_attempts: i64,
        delay_ms: i64,
        now_ms: i64,
    ) -> Result<i64, rusqlite::Error> {
        let next_run_at = now_ms.saturating_add(delay_ms.max(0));
        let conn = self.conn.lock().unwrap();
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM pipeline_jobs
                 WHERE pipeline_id = ?1 AND user_id = ?2 AND status = 'pending'
                 ORDER BY id ASC LIMIT 1",
                params![pipeline_id, user_id],
                |row| row.get(0),
            )
            .ok();
        if let Some(id) = existing {
            conn.execute(
                "UPDATE pipeline_jobs
                 SET source_path = ?1, file_name = ?2, next_run_at = ?3,
                     attempts = 0, last_error = NULL, updated_at = ?4
                 WHERE id = ?5",
                params![source_path, file_name, next_run_at, now_ms, id],
            )?;
            return Ok(id);
        }
        conn.execute(
            "INSERT INTO pipeline_jobs
             (pipeline_id, user_id, source_path, file_name, sha256, status, attempts, max_attempts, next_run_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, '', 'pending', 0, ?5, ?6, ?7, ?7)",
            params![
                pipeline_id,
                user_id,
                source_path,
                file_name,
                max_attempts.max(1),
                next_run_at,
                now_ms
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn claim_next_pipeline_job(
        &self,
        now_ms: i64,
    ) -> Result<Option<PipelineJobRecord>, rusqlite::Error> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let row_opt = {
            let mut stmt = tx.prepare(
                "SELECT id, pipeline_id, user_id, source_path, file_name, sha256, status, attempts, max_attempts, next_run_at, last_error, created_at, updated_at
                 FROM pipeline_jobs
                 WHERE status = 'pending' AND next_run_at <= ?1
                 ORDER BY id ASC
                 LIMIT 1",
            )?;
            let mut rows = stmt.query(params![now_ms])?;
            if let Some(row) = rows.next()? {
                Some(PipelineJobRecord {
                    id: row.get(0)?,
                    pipeline_id: row.get(1)?,
                    user_id: row.get(2)?,
                    source_path: row.get(3)?,
                    file_name: row.get(4)?,
                    sha256: row.get(5)?,
                    status: row.get(6)?,
                    attempts: row.get(7)?,
                    max_attempts: row.get(8)?,
                    next_run_at: row.get(9)?,
                    last_error: row.get(10)?,
                    created_at: row.get(11)?,
                    updated_at: row.get(12)?,
                })
            } else {
                None
            }
        };

        let Some(mut job) = row_opt else {
            tx.commit()?;
            return Ok(None);
        };

        job.attempts += 1;
        job.status = "processing".to_string();
        job.updated_at = now_ms;
        tx.execute(
            "UPDATE pipeline_jobs SET status = 'processing', attempts = ?1, updated_at = ?2 WHERE id = ?3",
            params![job.attempts, now_ms, job.id],
        )?;
        tx.commit()?;
        Ok(Some(job))
    }

    pub fn update_pipeline_job_source_path(
        &self,
        job_id: i64,
        new_source_path: &str,
    ) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE pipeline_jobs SET source_path = ?1, updated_at = ?2 WHERE id = ?3",
            params![new_source_path, now, job_id],
        )?;
        Ok(())
    }

    pub fn complete_pipeline_job(&self, job_id: i64) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE pipeline_jobs SET status = 'completed', last_error = NULL, updated_at = ?1 WHERE id = ?2",
            params![now, job_id],
        )?;
        Ok(())
    }

    pub fn retry_pipeline_job(
        &self,
        job_id: i64,
        next_run_at: i64,
        error: &str,
    ) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE pipeline_jobs SET status = 'pending', next_run_at = ?1, last_error = ?2, updated_at = ?3 WHERE id = ?4",
            params![next_run_at, error, now, job_id],
        )?;
        Ok(())
    }

    pub fn fail_pipeline_job(&self, job_id: i64, error: &str) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE pipeline_jobs SET status = 'failed', last_error = ?1, updated_at = ?2 WHERE id = ?3",
            params![error, now, job_id],
        )?;
        Ok(())
    }

    pub fn list_pipeline_jobs(&self) -> Result<Vec<PipelineJobRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, pipeline_id, user_id, source_path, file_name, sha256, status, attempts, max_attempts, next_run_at, last_error, created_at, updated_at
             FROM pipeline_jobs ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PipelineJobRecord {
                id: row.get(0)?,
                pipeline_id: row.get(1)?,
                user_id: row.get(2)?,
                source_path: row.get(3)?,
                file_name: row.get(4)?,
                sha256: row.get(5)?,
                status: row.get(6)?,
                attempts: row.get(7)?,
                max_attempts: row.get(8)?,
                next_run_at: row.get(9)?,
                last_error: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    // --- Token de serviço somente leitura (ticket #49) ---

    /// Cria um token de serviço e devolve o valor em claro uma única vez.
    /// No banco fica só o hash SHA-256.
    pub fn create_service_token(
        &self,
        user_id: &str,
        name: &str,
        scope: crate::service_tokens::ServiceTokenScope,
        groups: &[String],
        expires_in_days: Option<u64>,
    ) -> Result<crate::service_tokens::CreatedServiceToken, rusqlite::Error> {
        use crate::service_tokens::{
            generate_token, generate_token_id, hash_token, CreatedServiceToken, DEFAULT_EXPIRY_DAYS,
        };

        let io_err = |e: std::io::Error| {
            rusqlite::Error::InvalidParameterName(format!("entropia indisponível: {e}"))
        };
        let raw_token = generate_token().map_err(io_err)?;
        let id = generate_token_id().map_err(io_err)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let days = expires_in_days.unwrap_or(DEFAULT_EXPIRY_DAYS);
        let expires_at = now.saturating_add((days as i64).saturating_mul(86_400));

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO service_tokens
                 (id, user_id, name, scope, groups, token_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                user_id,
                name,
                scope.as_str(),
                groups.join(","),
                hash_token(&raw_token),
                now,
                expires_at
            ],
        )?;

        Ok(CreatedServiceToken {
            id,
            token: raw_token,
            expires_at,
        })
    }

    /// Valida um token pelo hash, checando revogação e expiração.
    pub fn verify_service_token(
        &self,
        raw_token: &str,
    ) -> Option<crate::service_tokens::VerifiedServiceToken> {
        use crate::service_tokens::{hash_token, ServiceTokenScope, VerifiedServiceToken};

        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT id, user_id, scope, groups, expires_at, revoked
                 FROM service_tokens WHERE token_hash = ?1",
                params![hash_token(raw_token)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .ok()?;

        let (id, user_id, scope_raw, groups_raw, expires_at, revoked) = row;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        if revoked != 0 || now >= expires_at {
            return None;
        }
        let scope = ServiceTokenScope::from_db(&scope_raw)?;
        let groups = groups_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        Some(VerifiedServiceToken {
            id,
            user_id,
            scope,
            groups,
        })
    }

    pub fn list_service_tokens(
        &self,
        user_id: &str,
    ) -> Result<Vec<crate::service_tokens::ServiceTokenInfo>, rusqlite::Error> {
        use crate::service_tokens::{ServiceTokenInfo, ServiceTokenScope};

        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, name, scope, groups, created_at, expires_at, revoked
             FROM service_tokens WHERE user_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![user_id], |row| {
            let scope_raw: String = row.get(3)?;
            let groups_raw: String = row.get(4)?;
            Ok(ServiceTokenInfo {
                id: row.get(0)?,
                user_id: row.get(1)?,
                name: row.get(2)?,
                scope: ServiceTokenScope::from_db(&scope_raw).unwrap_or(ServiceTokenScope::Read),
                groups: groups_raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect(),
                created_at: row.get(5)?,
                expires_at: row.get(6)?,
                revoked: row.get::<_, i64>(7)? != 0,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    /// Revoga um token da usuária. Retorna `false` se ele não existir.
    pub fn revoke_service_token(
        &self,
        user_id: &str,
        token_id: &str,
    ) -> Result<bool, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE service_tokens SET revoked = 1 WHERE user_id = ?1 AND id = ?2",
            params![user_id, token_id],
        )?;
        Ok(changed > 0)
    }

    /// Registra um acesso autenticado por token, sem conteúdo e sem o token.
    pub fn audit_service_token_access(
        &self,
        token_id: &str,
        route: &str,
        target: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO service_token_audit (token_id, route, target, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![token_id, route, target, now],
        )?;
        Ok(())
    }

    pub fn list_service_token_audit(
        &self,
        token_id: &str,
    ) -> Result<Vec<crate::service_tokens::ServiceTokenAuditEntry>, rusqlite::Error> {
        use crate::service_tokens::ServiceTokenAuditEntry;

        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, token_id, route, target, created_at
             FROM service_token_audit WHERE token_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![token_id], |row| {
            Ok(ServiceTokenAuditEntry {
                id: row.get(0)?,
                token_id: row.get(1)?,
                route: row.get(2)?,
                target: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    // --- Sync seletivo (#59): pastas fixadas por usuária/dispositivo ---

    pub fn pin_folder(
        &self,
        user_id: &str,
        device_id: &str,
        path: &str,
    ) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO pinned_folders (user_id, device_id, path, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![user_id, device_id, path, now],
        )?;
        Ok(())
    }

    pub fn unpin_folder(
        &self,
        user_id: &str,
        device_id: &str,
        path: &str,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM pinned_folders WHERE user_id = ?1 AND device_id = ?2 AND path = ?3",
            params![user_id, device_id, path],
        )?;
        Ok(())
    }

    pub fn list_pinned_folders(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<Vec<String>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT path FROM pinned_folders
             WHERE user_id = ?1 AND device_id = ?2 ORDER BY path ASC",
        )?;
        let rows = stmt.query_map(params![user_id, device_id], |row| row.get::<_, String>(0))?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    /// Arquivos da usuária para o manifesto de sync (#59).
    pub fn list_user_files(&self, user_id: &str) -> Result<Vec<FileRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, storage_path, file_name, file_size, sha256, mime_type, source, original_path, created_at, mtime, analysis_status
             FROM files WHERE user_id = ?1 ORDER BY storage_path ASC",
        )?;
        let rows = stmt.query_map(params![user_id], |row| {
            Ok(FileRecord {
                id: row.get(0)?,
                user_id: row.get(1)?,
                storage_path: row.get(2)?,
                file_name: row.get(3)?,
                file_size: row.get(4)?,
                sha256: row.get(5)?,
                mime_type: row.get(6)?,
                source: row.get(7)?,
                original_path: row.get(8)?,
                created_at: row.get(9)?,
                mtime: row.get(10)?,
                analysis_status: row.get(11)?,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    // --- Conflito no servidor (#60) ---

    /// (sha256, declared_mtime, arrived_at, mtime) do arquivo atual.
    pub fn file_sync_meta(
        &self,
        storage_path: &str,
    ) -> Result<Option<FileSyncMeta>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sha256, declared_mtime, arrived_at, mtime FROM files WHERE storage_path = ?1 LIMIT 1",
        )?;
        let mut rows = stmt.query(params![storage_path])?;
        if let Some(row) = rows.next()? {
            Ok(Some((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        } else {
            Ok(None)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_file_sync(
        &self,
        user_id: &str,
        storage_path: &str,
        file_name: &str,
        file_size: i64,
        sha256: &str,
        mime_type: &str,
        declared_mtime: i64,
        arrived_at: i64,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO files (user_id, storage_path, file_name, file_size, sha256, mime_type, created_at, mtime, declared_mtime, arrived_at, analysis_status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?8, ?7, ?7, ?8, 'pending')
             ON CONFLICT(storage_path) DO UPDATE SET
                 file_size = excluded.file_size,
                 sha256 = excluded.sha256,
                 mime_type = excluded.mime_type,
                 mtime = excluded.mtime,
                 declared_mtime = excluded.declared_mtime,
                 arrived_at = excluded.arrived_at",
            params![
                user_id,
                storage_path,
                file_name,
                file_size,
                sha256,
                mime_type,
                declared_mtime,
                arrived_at
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_conflict(
        &self,
        user_id: &str,
        path: &str,
        winner_sha256: &str,
        loser_sha256: &str,
        winner_declared_mtime: i64,
        loser_declared_mtime: i64,
        winner_arrived_at: i64,
        loser_arrived_at: i64,
        device_id: Option<&str>,
    ) -> Result<i64, rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO conflicts (user_id, path, winner_sha256, loser_sha256,
                winner_declared_mtime, loser_declared_mtime,
                winner_arrived_at, loser_arrived_at, loser_storage_path,
                device_id, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '', ?9, 'pending', ?10)",
            params![
                user_id,
                path,
                winner_sha256,
                loser_sha256,
                winner_declared_mtime,
                loser_declared_mtime,
                winner_arrived_at,
                loser_arrived_at,
                device_id,
                now
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn set_conflict_loser_path(
        &self,
        id: i64,
        loser_storage_path: &str,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE conflicts SET loser_storage_path = ?1 WHERE id = ?2",
            params![loser_storage_path, id],
        )?;
        Ok(())
    }

    pub fn set_conflict_status(&self, id: i64, status: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE conflicts SET status = ?1 WHERE id = ?2",
            params![status, id],
        )?;
        Ok(())
    }

    fn conflict_from_row(row: &rusqlite::Row<'_>) -> Result<ConflictRecord, rusqlite::Error> {
        Ok(ConflictRecord {
            id: row.get(0)?,
            user_id: row.get(1)?,
            path: row.get(2)?,
            winner_sha256: row.get(3)?,
            loser_sha256: row.get(4)?,
            winner_declared_mtime: row.get(5)?,
            loser_declared_mtime: row.get(6)?,
            winner_arrived_at: row.get(7)?,
            loser_arrived_at: row.get(8)?,
            loser_storage_path: row.get(9)?,
            device_id: row.get(10)?,
            status: row.get(11)?,
            created_at: row.get(12)?,
        })
    }

    pub fn get_conflict(&self, id: i64) -> Result<Option<ConflictRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, path, winner_sha256, loser_sha256,
                    winner_declared_mtime, loser_declared_mtime,
                    winner_arrived_at, loser_arrived_at, loser_storage_path,
                    device_id, status, created_at
             FROM conflicts WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Self::conflict_from_row(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_conflicts(&self, user_id: &str) -> Result<Vec<ConflictRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, path, winner_sha256, loser_sha256,
                    winner_declared_mtime, loser_declared_mtime,
                    winner_arrived_at, loser_arrived_at, loser_storage_path,
                    device_id, status, created_at
             FROM conflicts WHERE user_id = ?1
             ORDER BY (status != 'pending') ASC, id DESC",
        )?;
        let rows = stmt.query_map(params![user_id], Self::conflict_from_row)?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    // --- Remoção automática (#65): prazo configurável por dispositivo ---

    /// Prazo de remoção do dispositivo; sem configuração, o padrão
    /// da ADR-007 (90 dias).
    pub fn get_retention_days(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<i64, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT retention_days FROM device_settings
             WHERE user_id = ?1 AND device_id = ?2 LIMIT 1",
        )?;
        let mut rows = stmt.query(params![user_id, device_id])?;
        if let Some(row) = rows.next()? {
            row.get(0)
        } else {
            Ok(crate::offload::DEFAULT_RETENTION_DAYS)
        }
    }

    // --- Apagar em todos (#67): tombstones ---

    fn purge_expired_tombstones_tx(conn: &Connection, now_ms: i64) -> Result<(), rusqlite::Error> {
        conn.execute(
            "DELETE FROM tombstone_acks WHERE (user_id, path) IN
             (SELECT user_id, path FROM tombstones WHERE expires_at <= ?1)",
            params![now_ms],
        )?;
        conn.execute(
            "DELETE FROM tombstones WHERE expires_at <= ?1",
            params![now_ms],
        )?;
        Ok(())
    }

    pub fn create_tombstone(
        &self,
        user_id: &str,
        path: &str,
        sha256: Option<&str>,
        deleted_at: i64,
        expires_at: i64,
        device_id: Option<&str>,
    ) -> Result<TombstoneRecord, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO tombstones (user_id, path, sha256, deleted_at, expires_at, device_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(user_id, path) DO UPDATE SET
                 sha256 = excluded.sha256,
                 deleted_at = excluded.deleted_at,
                 expires_at = excluded.expires_at,
                 device_id = excluded.device_id",
            params![user_id, path, sha256, deleted_at, expires_at, device_id],
        )?;
        // Quem apagou já confirmou por construção.
        if let Some(device) = device_id {
            conn.execute(
                "INSERT OR REPLACE INTO tombstone_acks (user_id, path, device_id, acked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![user_id, path, device, deleted_at],
            )?;
        }
        Ok(TombstoneRecord {
            user_id: user_id.to_string(),
            path: path.to_string(),
            sha256: sha256.map(|s| s.to_string()),
            deleted_at,
            expires_at,
            device_id: device_id.map(|s| s.to_string()),
        })
    }

    /// Tombstone vigente do caminho; expirado é expurgado e some.
    pub fn get_tombstone(
        &self,
        user_id: &str,
        path: &str,
        now_ms: i64,
    ) -> Result<Option<TombstoneRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        Self::purge_expired_tombstones_tx(&conn, now_ms)?;
        let mut stmt = conn.prepare(
            "SELECT user_id, path, sha256, deleted_at, expires_at, device_id
             FROM tombstones WHERE user_id = ?1 AND path = ?2 LIMIT 1",
        )?;
        let mut rows = stmt.query(params![user_id, path])?;
        if let Some(row) = rows.next()? {
            Ok(Some(TombstoneRecord {
                user_id: row.get(0)?,
                path: row.get(1)?,
                sha256: row.get(2)?,
                deleted_at: row.get(3)?,
                expires_at: row.get(4)?,
                device_id: row.get(5)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn list_pending_tombstones(
        &self,
        user_id: &str,
        device_id: &str,
        now_ms: i64,
    ) -> Result<Vec<TombstoneRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        Self::purge_expired_tombstones_tx(&conn, now_ms)?;
        let mut stmt = conn.prepare(
            "SELECT t.user_id, t.path, t.sha256, t.deleted_at, t.expires_at, t.device_id
             FROM tombstones t
             WHERE t.user_id = ?1 AND NOT EXISTS (
                 SELECT 1 FROM tombstone_acks a
                 WHERE a.user_id = t.user_id AND a.path = t.path AND a.device_id = ?2)
             ORDER BY t.path ASC",
        )?;
        let rows = stmt.query_map(params![user_id, device_id], |row| {
            Ok(TombstoneRecord {
                user_id: row.get(0)?,
                path: row.get(1)?,
                sha256: row.get(2)?,
                deleted_at: row.get(3)?,
                expires_at: row.get(4)?,
                device_id: row.get(5)?,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    pub fn ack_tombstones(
        &self,
        user_id: &str,
        device_id: &str,
        paths: &[String],
        now_ms: i64,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        for path in paths {
            conn.execute(
                "INSERT OR REPLACE INTO tombstone_acks (user_id, path, device_id, acked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![user_id, path, device_id, now_ms],
            )?;
        }
        Ok(())
    }

    pub fn clear_tombstone(&self, user_id: &str, path: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM tombstone_acks WHERE user_id = ?1 AND path = ?2",
            params![user_id, path],
        )?;
        conn.execute(
            "DELETE FROM tombstones WHERE user_id = ?1 AND path = ?2",
            params![user_id, path],
        )?;
        Ok(())
    }

    // --- Favorito (#66): estado da usuária, sincronizado ---

    pub fn set_favorite(
        &self,
        user_id: &str,
        path: &str,
        favorite: bool,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        if favorite {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            conn.execute(
                "INSERT OR IGNORE INTO favorites (user_id, path, created_at)
                 VALUES (?1, ?2, ?3)",
                params![user_id, path, now],
            )?;
        } else {
            conn.execute(
                "DELETE FROM favorites WHERE user_id = ?1 AND path = ?2",
                params![user_id, path],
            )?;
        }
        Ok(())
    }

    pub fn list_favorites(&self, user_id: &str) -> Result<Vec<String>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT path FROM favorites WHERE user_id = ?1 ORDER BY path ASC")?;
        let rows = stmt.query_map(params![user_id], |row| row.get::<_, String>(0))?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    pub fn set_retention_days(
        &self,
        user_id: &str,
        device_id: &str,
        retention_days: i64,
    ) -> Result<(), rusqlite::Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO device_settings (user_id, device_id, retention_days, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id, device_id) DO UPDATE SET
                 retention_days = excluded.retention_days,
                 updated_at = excluded.updated_at",
            params![user_id, device_id, retention_days, now],
        )?;
        Ok(())
    }
}
