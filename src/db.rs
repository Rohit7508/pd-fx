use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::security::sanitize_id;
use crate::workspaces::normalize_slot;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrandKit {
    pub user_id: String,
    pub shop_name: String,
    pub tagline: String,
    pub phone: String,
    pub handle: String,
    pub address: String,
    pub primary_color: String,
    pub accent_color: String,
    pub default_styles: Vec<String>,
    pub logo_path: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobAsset {
    pub id: String,
    pub job_id: String,
    pub slot: String,
    pub original_name: String,
    pub raw_path: String,
    pub normalized_path: Option<String>,
    pub media_info_json: Option<String>,
    pub inherited_from_brand_kit: bool,
    pub added_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub job_id: String,
    pub user_id: String,
    pub status: String,
    pub source: String,
    pub reply_to: Option<String>,
    pub prompt: String,
    pub aspect_ratio: String,
    pub style_pack: String,
    pub status_message: String,
    pub output_video_path: Option<String>,
    pub trigger_info_json: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobDetail {
    pub job: JobRecord,
    pub brand_kit: BrandKit,
    pub assets: Vec<JobAsset>,
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(db_path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(Duration::from_secs(5))?;

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS brand_kits (
                user_id TEXT PRIMARY KEY,
                shop_name TEXT NOT NULL DEFAULT '',
                tagline TEXT NOT NULL DEFAULT '',
                phone TEXT NOT NULL DEFAULT '',
                handle TEXT NOT NULL DEFAULT '',
                address TEXT NOT NULL DEFAULT '',
                primary_color TEXT NOT NULL DEFAULT '#e50914',
                accent_color TEXT NOT NULL DEFAULT '#f5b82e',
                default_styles_json TEXT NOT NULL DEFAULT '["vox","breakdown","graph","map-route"]',
                logo_path TEXT,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS jobs (
                job_id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                status TEXT NOT NULL,
                source TEXT NOT NULL,
                reply_to TEXT,
                prompt TEXT NOT NULL DEFAULT '',
                aspect_ratio TEXT NOT NULL DEFAULT '9:16',
                style_pack TEXT NOT NULL DEFAULT 'cinematic-multi-template',
                status_message TEXT NOT NULL DEFAULT '',
                output_video_path TEXT,
                trigger_info_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_jobs_user_updated ON jobs(user_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_jobs_status ON jobs(status);

            CREATE TABLE IF NOT EXISTS job_assets (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                slot TEXT NOT NULL,
                original_name TEXT NOT NULL,
                raw_path TEXT NOT NULL,
                normalized_path TEXT,
                media_info_json TEXT,
                inherited_from_brand_kit INTEGER NOT NULL DEFAULT 0,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS job_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                level TEXT NOT NULL,
                message TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS job_sfx (
                job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                track_path TEXT NOT NULL,
                track_kind TEXT NOT NULL,
                PRIMARY KEY (job_id, track_path)
            );

            CREATE TABLE IF NOT EXISTS user_memory (
                user_id TEXT NOT NULL,
                memory_key TEXT NOT NULL,
                memory_value TEXT NOT NULL,
                hit_count INTEGER NOT NULL DEFAULT 1,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (user_id, memory_key)
            );

            CREATE TABLE IF NOT EXISTS user_edit_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id TEXT NOT NULL,
                job_id TEXT NOT NULL,
                note TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            "#,
        )?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn get_brand_kit(&self, user_id: &str) -> anyhow::Result<BrandKit> {
        let uid = sanitize_id(user_id, "guest");
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let row: Option<BrandKit> = conn
            .query_row(
                "SELECT user_id, shop_name, tagline, phone, handle, address, primary_color, accent_color, default_styles_json, logo_path, updated_at FROM brand_kits WHERE user_id = ?1",
                params![uid],
                |r| {
                    let styles_str: String = r.get(8)?;
                    let styles = serde_json::from_str(&styles_str).unwrap_or_else(|_| {
                        vec!["vox".into(), "breakdown".into(), "graph".into(), "map-route".into()]
                    });
                    Ok(BrandKit {
                        user_id: r.get(0)?,
                        shop_name: r.get(1)?,
                        tagline: r.get(2)?,
                        phone: r.get(3)?,
                        handle: r.get(4)?,
                        address: r.get(5)?,
                        primary_color: r.get(6)?,
                        accent_color: r.get(7)?,
                        default_styles: styles,
                        logo_path: r.get(9)?,
                        updated_at: r.get(10)?,
                    })
                },
            )
            .optional()?;

        Ok(row.unwrap_or_else(|| BrandKit {
            user_id: uid,
            shop_name: String::new(),
            tagline: String::new(),
            phone: String::new(),
            handle: String::new(),
            address: String::new(),
            primary_color: "#e50914".into(),
            accent_color: "#f5b82e".into(),
            default_styles: vec!["vox".into(), "breakdown".into(), "graph".into(), "map-route".into()],
            logo_path: None,
            updated_at: Utc::now().to_rfc3339(),
        }))
    }

    pub fn upsert_brand_kit(&self, kit: &BrandKit) -> anyhow::Result<BrandKit> {
        let uid = sanitize_id(&kit.user_id, "guest");
        let now = Utc::now().to_rfc3339();
        let styles_json = serde_json::to_string(&kit.default_styles)?;
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            r#"
            INSERT INTO brand_kits (user_id, shop_name, tagline, phone, handle, address, primary_color, accent_color, default_styles_json, logo_path, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(user_id) DO UPDATE SET
                shop_name = excluded.shop_name,
                tagline = excluded.tagline,
                phone = excluded.phone,
                handle = excluded.handle,
                address = excluded.address,
                primary_color = excluded.primary_color,
                accent_color = excluded.accent_color,
                default_styles_json = excluded.default_styles_json,
                logo_path = COALESCE(excluded.logo_path, brand_kits.logo_path),
                updated_at = excluded.updated_at
            "#,
            params![
                uid,
                kit.shop_name,
                kit.tagline,
                kit.phone,
                kit.handle,
                kit.address,
                kit.primary_color,
                kit.accent_color,
                styles_json,
                kit.logo_path,
                now
            ],
        )?;
        drop(conn);
        self.get_brand_kit(&uid)
    }

    pub fn create_job(
        &self,
        user_id: &str,
        source: &str,
        reply_to: Option<&str>,
        prompt: &str,
        aspect_ratio: &str,
        style_pack: &str,
    ) -> anyhow::Result<JobRecord> {
        let uid = sanitize_id(user_id, "guest");
        let stamp = Utc::now().format("%Y%m%d%H%M%S");
        let short = &Uuid::new_v4().simple().to_string()[..6];
        let job_id = format!("job_{stamp}_{short}");
        let now = Utc::now().to_rfc3339();
        let status_msg = "Job created. Waiting for media ingestion.";

        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            r#"
            INSERT INTO jobs (job_id, user_id, status, source, reply_to, prompt, aspect_ratio, style_pack, status_message, created_at, updated_at)
            VALUES (?1, ?2, 'pending_assets', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
            "#,
            params![job_id, uid, source, reply_to, prompt, aspect_ratio, style_pack, status_msg, now],
        )?;
        conn.execute(
            "INSERT INTO job_logs (job_id, level, message, created_at) VALUES (?1, 'info', ?2, ?3)",
            params![job_id, format!("Job created via {source}"), now],
        )?;
        drop(conn);
        self.get_job(&job_id)?.ok_or_else(|| anyhow::anyhow!("failed to reload created job"))
    }

    pub fn get_job(&self, job_id: &str) -> anyhow::Result<Option<JobRecord>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.query_row(
            "SELECT job_id, user_id, status, source, reply_to, prompt, aspect_ratio, style_pack, status_message, output_video_path, trigger_info_json, created_at, updated_at FROM jobs WHERE job_id = ?1",
            params![job_id],
            Self::map_job_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_job_detail(&self, job_id: &str) -> anyhow::Result<Option<JobDetail>> {
        let Some(job) = self.get_job(job_id)? else {
            return Ok(None);
        };
        let brand_kit = self.get_brand_kit(&job.user_id)?;
        let assets = self.list_job_assets(&job.job_id)?;
        Ok(Some(JobDetail { job, brand_kit, assets }))
    }

    pub fn list_jobs(&self, user_id: Option<&str>, statuses: Option<&[&str]>, limit: usize) -> anyhow::Result<Vec<JobRecord>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let mut sql = String::from(
            "SELECT job_id, user_id, status, source, reply_to, prompt, aspect_ratio, style_pack, status_message, output_video_path, trigger_info_json, created_at, updated_at FROM jobs WHERE 1=1",
        );
        let mut dyn_params: Vec<String> = Vec::new();
        if let Some(uid) = user_id {
            dyn_params.push(sanitize_id(uid, "guest"));
            sql.push_str(&format!(" AND user_id = ?{}", dyn_params.len()));
        }
        if let Some(st_list) = statuses
            && !st_list.is_empty()
        {
            let placeholders: Vec<String> = st_list
                .iter()
                .map(|s| {
                    dyn_params.push((*s).to_string());
                    format!("?{}", dyn_params.len())
                })
                .collect();
            sql.push_str(&format!(" AND status IN ({})", placeholders.join(",")));
        }
        sql.push_str(" ORDER BY updated_at DESC LIMIT ?");
        dyn_params.push(limit.max(1).to_string());

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(dyn_params.iter()), Self::map_job_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn update_job_status(
        &self,
        job_id: &str,
        status: &str,
        status_message: Option<&str>,
        output_video_path: Option<&str>,
        trigger_info_json: Option<&str>,
    ) -> anyhow::Result<JobRecord> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let changed = conn.execute(
            r#"
            UPDATE jobs SET
                status = ?2,
                status_message = COALESCE(?3, status_message),
                output_video_path = COALESCE(?4, output_video_path),
                trigger_info_json = COALESCE(?5, trigger_info_json),
                updated_at = ?6
            WHERE job_id = ?1
            "#,
            params![job_id, status, status_message, output_video_path, trigger_info_json, now],
        )?;
        if changed == 0 {
            anyhow::bail!("job not found: {job_id}");
        }
        conn.execute(
            "INSERT INTO job_logs (job_id, level, message, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                job_id,
                if status == "failed" { "error" } else { "info" },
                format!("Status -> {status}{}", status_message.map(|m| format!(": {m}")).unwrap_or_default()),
                now
            ],
        )?;
        drop(conn);
        self.get_job(job_id)?.ok_or_else(|| anyhow::anyhow!("job missing after update"))
    }

    pub fn add_job_asset(
        &self,
        job_id: &str,
        slot: &str,
        original_name: &str,
        raw_path: &str,
        inherited_from_brand_kit: bool,
    ) -> anyhow::Result<JobAsset> {
        let id = format!("asset_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let clean_slot = normalize_slot(slot);
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            r#"
            INSERT INTO job_assets (id, job_id, slot, original_name, raw_path, inherited_from_brand_kit, added_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
            params![id, job_id, clean_slot, original_name, raw_path, inherited_from_brand_kit as i64, now],
        )?;
        Ok(JobAsset {
            id,
            job_id: job_id.to_string(),
            slot: clean_slot.to_string(),
            original_name: original_name.to_string(),
            raw_path: raw_path.to_string(),
            normalized_path: None,
            media_info_json: None,
            inherited_from_brand_kit,
            added_at: now,
        })
    }

    pub fn update_asset_normalized(
        &self,
        asset_id: &str,
        normalized_path: &str,
        media_info_json: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            "UPDATE job_assets SET normalized_path = ?2, media_info_json = ?3 WHERE id = ?1",
            params![asset_id, normalized_path, media_info_json],
        )?;
        Ok(())
    }

    pub fn list_job_assets(&self, job_id: &str) -> anyhow::Result<Vec<JobAsset>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT id, job_id, slot, original_name, raw_path, normalized_path, media_info_json, inherited_from_brand_kit, added_at FROM job_assets WHERE job_id = ?1 ORDER BY added_at ASC",
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            let inherited: i64 = r.get(7)?;
            Ok(JobAsset {
                id: r.get(0)?,
                job_id: r.get(1)?,
                slot: r.get(2)?,
                original_name: r.get(3)?,
                raw_path: r.get(4)?,
                normalized_path: r.get(5)?,
                media_info_json: r.get(6)?,
                inherited_from_brand_kit: inherited != 0,
                added_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn set_job_prompt(&self, job_id: &str, prompt: &str) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            "UPDATE jobs SET prompt = ?2, updated_at = ?3 WHERE job_id = ?1",
            params![job_id, prompt, now],
        )?;
        Ok(())
    }

    pub fn add_job_log(&self, job_id: &str, level: &str, message: &str) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            "INSERT INTO job_logs (job_id, level, message, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![job_id, level, message, now],
        )?;
        Ok(())
    }

    pub fn list_job_logs(&self, job_id: &str, limit: usize) -> anyhow::Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT level, message, created_at FROM job_logs WHERE job_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![job_id, limit.clamp(1, 200) as i64], |r| {
            Ok(serde_json::json!({
                "level": r.get::<_, String>(0)?,
                "message": r.get::<_, String>(1)?,
                "created_at": r.get::<_, String>(2)?,
            }))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn add_job_sfx(&self, job_id: &str, track_path: &str, track_kind: &str) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            "INSERT OR IGNORE INTO job_sfx (job_id, track_path, track_kind) VALUES (?1, ?2, ?3)",
            params![job_id, track_path, track_kind],
        )?;
        Ok(())
    }

    pub fn list_job_sfx(&self, job_id: &str) -> anyhow::Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let mut stmt = conn.prepare("SELECT track_path, track_kind FROM job_sfx WHERE job_id = ?1")?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok(serde_json::json!({
                "path": r.get::<_, String>(0)?,
                "kind": r.get::<_, String>(1)?
            }))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Save a compact learned style preference or edit lesson for a user (`user_memory`).
    pub fn upsert_user_memory(&self, user_id: &str, key: &str, value: &str) -> anyhow::Result<()> {
        let uid = sanitize_id(user_id, "guest");
        let clean_key = sanitize_id(key, "pref");
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            r#"
            INSERT INTO user_memory (user_id, memory_key, memory_value, hit_count, updated_at)
            VALUES (?1, ?2, ?3, 1, ?4)
            ON CONFLICT(user_id, memory_key) DO UPDATE SET
                memory_value = excluded.memory_value,
                hit_count = user_memory.hit_count + 1,
                updated_at = excluded.updated_at
            "#,
            params![uid, clean_key, value.trim(), now],
        )?;
        Ok(())
    }

    /// Delete a specific learned preference rule for a user.
    pub fn delete_user_memory(&self, user_id: &str, key: &str) -> anyhow::Result<bool> {
        let uid = sanitize_id(user_id, "guest");
        let clean_key = sanitize_id(key, "pref");
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let deleted = conn.execute(
            "DELETE FROM user_memory WHERE user_id = ?1 AND memory_key = ?2",
            params![uid, clean_key],
        )?;
        Ok(deleted > 0)
    }

    /// Record a short edit summary or revision feedback into user history (capped in queries for low token cost).
    pub fn record_edit_history(&self, user_id: &str, job_id: &str, note: &str) -> anyhow::Result<()> {
        let uid = sanitize_id(user_id, "guest");
        let now = Utc::now().to_rfc3339();
        let trimmed: String = note.trim().chars().take(240).collect();
        if trimmed.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        conn.execute(
            "INSERT INTO user_edit_history (user_id, job_id, note, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![uid, job_id, trimmed, now],
        )?;
        Ok(())
    }

    /// Return token-optimized compact user editing memory (preferences + last 5 learned notes).
    pub fn get_compact_user_memory(&self, user_id: &str) -> anyhow::Result<serde_json::Value> {
        let uid = sanitize_id(user_id, "guest");
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        let mut stmt1 = conn.prepare(
            "SELECT memory_key, memory_value, hit_count FROM user_memory WHERE user_id = ?1 ORDER BY hit_count DESC, updated_at DESC LIMIT 12",
        )?;
        let prefs: Vec<serde_json::Value> = stmt1
            .query_map(params![uid], |r| {
                Ok(serde_json::json!({
                    "k": r.get::<_, String>(0)?,
                    "v": r.get::<_, String>(1)?,
                    "hits": r.get::<_, i64>(2)?
                }))
            })?
            .flatten()
            .collect();

        let mut stmt2 = conn.prepare(
            "SELECT job_id, note, created_at FROM user_edit_history WHERE user_id = ?1 ORDER BY id DESC LIMIT 5",
        )?;
        let history: Vec<serde_json::Value> = stmt2
            .query_map(params![uid], |r| {
                Ok(serde_json::json!({
                    "job": r.get::<_, String>(0)?,
                    "note": r.get::<_, String>(1)?
                }))
            })?
            .flatten()
            .collect();

        Ok(serde_json::json!({
            "user_id": uid,
            "preferences": prefs,
            "recent_lessons": history
        }))
    }

    fn map_job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
        Ok(JobRecord {
            job_id: r.get(0)?,
            user_id: r.get(1)?,
            status: r.get(2)?,
            source: r.get(3)?,
            reply_to: r.get(4)?,
            prompt: r.get(5)?,
            aspect_ratio: r.get(6)?,
            style_pack: r.get(7)?,
            status_message: r.get(8)?,
            output_video_path: r.get(9)?,
            trigger_info_json: r.get(10)?,
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
        })
    }
}
