use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::process::Command;
use tokio::sync::{broadcast, Semaphore};
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::db::{Database, JobDetail, JobRecord};
use crate::media::normalize_asset_file;
use crate::security::sign_internal_payload;
use crate::vault::EncryptedVault;
use crate::workspaces::ensure_job_workspace;

#[derive(Clone)]
pub struct JobCoordinator {
    pub config: AppConfig,
    pub db: Database,
    pub http: reqwest::Client,
    pub events_tx: broadcast::Sender<String>,
    pub vault: Option<Arc<EncryptedVault>>,
    render_slots: Arc<Semaphore>,
}

impl JobCoordinator {
    pub fn new(config: AppConfig, db: Database) -> Self {
        let permits = config.max_concurrent_renders.max(1);
        let (events_tx, _) = broadcast::channel(256);
        Self {
            config,
            db,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .expect("reqwest client"),
            events_tx,
            vault: None,
            render_slots: Arc::new(Semaphore::new(permits)),
        }
    }

    pub fn emit_event(&self, job_id: &str, kind: &str, extra: serde_json::Value) {
        let payload = json!({
            "job_id": job_id,
            "kind": kind,
            "data": extra,
            "at": chrono::Utc::now().to_rfc3339()
        });
        let _ = self.events_tx.send(payload.to_string());
    }

    /// Spawn async background ingestion + Antigravity trigger for a job.
    pub fn spawn_process_job(&self, job_id: String) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(err) = this.process_job(&job_id).await {
                warn!("job {job_id} processing failed: {err:#}");
                let _ = this
                    .db
                    .update_job_status(&job_id, "failed", Some(&format!("Pipeline error: {err}")), None, None);
            }
        });
    }

    pub async fn process_job(&self, job_id: &str) -> anyhow::Result<JobRecord> {
        let Some(detail) = self.db.get_job_detail(job_id)? else {
            anyhow::bail!("job not found: {job_id}");
        };

        let jp = ensure_job_workspace(&self.config.workspaces_dir, &detail.job.user_id, job_id)?;
        let _ = self.db.update_job_status(
            job_id,
            "normalizing",
            Some("Normalizing uploaded media into BT.709 1080x1920 SDR..."),
            None,
            None,
        );
        self.emit_event(job_id, "status", json!({ "status": "normalizing" }));

        // Normalize un-normalized assets concurrently for fast ingest
        let auto_ingest = self.config.auto_ingest_ffmpeg;
        let norm_dir = jp.normalized_dir.clone();
        let tasks: Vec<_> = detail
            .assets
            .iter()
            .filter(|a| !a.normalized_path.as_ref().map(|p| Path::new(p).exists()).unwrap_or(false))
            .map(|asset| {
                let id = asset.id.clone();
                let slot = asset.slot.clone();
                let raw = Path::new(&asset.raw_path).to_path_buf();
                let nd = norm_dir.clone();
                async move {
                    let (norm_path, probe) = normalize_asset_file(&slot, &raw, &nd, auto_ingest).await;
                    (id, norm_path, probe)
                }
            })
            .collect();

        for (id, norm_path, probe) in futures_util::future::join_all(tasks).await {
            let probe_json = serde_json::to_string(&probe)?;
            self.db
                .update_asset_normalized(&id, &norm_path.display().to_string(), Some(&probe_json))?;
        }

        self.db.update_job_status(
            job_id,
            "queued",
            Some("Assets normalized. Waiting for render slot..."),
            None,
            None,
        )?;

        let _permit = self.render_slots.acquire().await?;
        let updated_detail = self
            .db
            .get_job_detail(job_id)?
            .ok_or_else(|| anyhow::anyhow!("job missing before trigger"))?;

        let trigger_res = self.trigger_antigravity(&updated_detail, &jp.project_dir, &jp.output_dir).await;
        let triggered = trigger_res.get("triggered").and_then(|v| v.as_bool()).unwrap_or(false);
        let next_status = if triggered { "editing" } else { "ready_for_agent" };
        let status_msg = if triggered {
            "Antigravity autonomous edit session launched."
        } else {
            "Normalized and ready for Antigravity MCP (`list_pending_jobs`)."
        };

        let updated = self.db.update_job_status(
            job_id,
            next_status,
            Some(status_msg),
            None,
            Some(&trigger_res.to_string()),
        )?;
        self.emit_event(
            job_id,
            "status",
            json!({ "status": updated.status, "status_message": updated.status_message }),
        );
        Ok(updated)
    }

    /// Send a live revision / edit command from Phone PWA remote control directly to Antigravity.
    pub async fn trigger_antigravity_revision(&self, job_id: &str, command_text: &str) -> anyhow::Result<serde_json::Value> {
        let Some(detail) = self.db.get_job_detail(job_id)? else {
            anyhow::bail!("job not found: {job_id}");
        };
        let jp = ensure_job_workspace(&self.config.workspaces_dir, &detail.job.user_id, job_id)?;
        let _ = self.db.record_edit_history(&detail.job.user_id, job_id, &format!("Revision requested: {command_text}"));
        let _ = self.db.add_job_log(job_id, "info", &format!("Remote phone command: {command_text}"));
        let _ = self.db.update_job_status(
            job_id,
            "editing",
            Some(&format!("Applying remote edit: {command_text}")),
            None,
            None,
        );
        self.emit_event(
            job_id,
            "status",
            json!({ "status": "editing", "status_message": format!("Remote command: {command_text}") }),
        );

        let (ls_addr, csrf) = match (
            self.config.antigravity_ls_address.as_ref(),
            self.config.antigravity_csrf_token.as_ref(),
        ) {
            (Some(a), Some(c)) => (a.clone(), c.clone()),
            _ => {
                if let Some(ref vault) = self.vault
                    && let Some(vc) = vault.get_antigravity_config()
                {
                    (vc.address, vc.csrf_token)
                } else {
                    return Ok(json!({
                        "triggered": false,
                        "mode": "queued_for_mcp",
                        "reason": "Saved remote edit instruction on job. Antigravity picks it up on next MCP check."
                    }));
                }
            }
        };

        let endpoint = format!("http://{ls_addr}/product.v1.ConversationService/CreateConversation");
        let prompt_text = format!(
            "Remote revision requested from mobile device for job `{job_id}` (user `{}`):\n\n{}\n\nWorkspace project dir: `{}`\nLive previews dir: `{}`\nOutput dir: `{}`\nCall `get_job_details(\"{job_id}\")`, apply changes to the HyperFrames composition, capture snapshot/draft frames with `publish_live_preview` so the phone updates live, and re-deliver with `deliver_video_to_user`.",
            detail.job.user_id,
            command_text,
            jp.project_dir.display(),
            jp.previews_dir.display(),
            jp.output_dir.display()
        );
        let payload = json!({
            "title": format!("PD-FX Remote Edit ({job_id})"),
            "model": self.config.antigravity_model,
            "tags": ["pd-fx", "remote-edit", format!("job:{job_id}")],
            "prompt": [{ "text": prompt_text }]
        });

        let res = self
            .http
            .post(endpoint)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", &csrf)
            .json(&payload)
            .send()
            .await;

        match res {
            Ok(r) if r.status().is_success() => {
                let body: serde_json::Value = r.json().await.unwrap_or_default();
                Ok(json!({ "triggered": true, "mode": "conversation_service", "response": body }))
            }
            Ok(r) => {
                let status = r.status().as_u16();
                let err = r.text().await.unwrap_or_default();
                Ok(json!({ "triggered": false, "status": status, "error": err }))
            }
            Err(e) => Ok(json!({ "triggered": false, "error": e.to_string() })),
        }
    }

    /// Launch the downloaded HyperFrames Desktop App on the host for this job's project folder.
    pub async fn open_in_hyperframes_app(&self, job_id: &str) -> anyhow::Result<serde_json::Value> {
        let Some(detail) = self.db.get_job_detail(job_id)? else {
            anyhow::bail!("job not found: {job_id}");
        };
        let jp = ensure_job_workspace(&self.config.workspaces_dir, &detail.job.user_id, job_id)?;
        Self::ensure_starter_hyperframes_project(&jp.project_dir, &detail)?;
        let npx_bin = if cfg!(windows) { "npx.cmd" } else { "npx" };
        let output = Command::new(npx_bin)
            .current_dir(&jp.project_dir)
            .args(["--yes", "hyperframes", "open", "--json"])
            .arg(".")
            .output()
            .await?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let raw_err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let clean_err = raw_err
            .lines()
            .filter(|l| !l.contains("[hyperframes] .env: ignoring"))
            .collect::<Vec<_>>()
            .join("\n");
        let _ = self.db.add_job_log(job_id, "info", "Opened project in HyperFrames Desktop App");
        Ok(json!({
            "ok": output.status.success(),
            "message": if output.status.success() { "Opened project in HyperFrames Desktop App" } else { "HyperFrames open exited with error" },
            "project_dir": jp.project_dir,
            "stdout": stdout,
            "stderr": clean_err
        }))
    }

    /// Start lightweight browser HyperFrames player (`hyperframes play --no-open --port 3003`) for live preview.
    pub async fn start_hyperframes_player(&self, job_id: &str, port: u16) -> anyhow::Result<serde_json::Value> {
        let Some(detail) = self.db.get_job_detail(job_id)? else {
            anyhow::bail!("job not found: {job_id}");
        };
        let jp = ensure_job_workspace(&self.config.workspaces_dir, &detail.job.user_id, job_id)?;
        Self::ensure_starter_hyperframes_project(&jp.project_dir, &detail)?;
        let npx_bin = if cfg!(windows) { "npx.cmd" } else { "npx" };
        let _child = Command::new(npx_bin)
            .current_dir(&jp.project_dir)
            .args(["--yes", "hyperframes", "play", "--no-open", "--port", &port.to_string()])
            .arg(".")
            .spawn()?;

        let host_url = self
            .config
            .public_base_url
            .replace(&format!(":{}", self.config.port), &format!(":{port}"));
        let _ = self.db.add_job_log(job_id, "info", &format!("Started HyperFrames player at {host_url}"));
        Ok(json!({
            "ok": true,
            "player_port": port,
            "player_url": host_url,
            "project_dir": jp.project_dir
        }))
    }

    fn ensure_starter_hyperframes_project(project_dir: &Path, detail: &JobDetail) -> anyhow::Result<()> {
        let index_html = project_dir.join("index.html");
        if index_html.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(project_dir)?;
        let shop = if detail.brand_kit.shop_name.trim().is_empty() {
            detail.job.user_id.as_str()
        } else {
            detail.brand_kit.shop_name.as_str()
        };
        let starter_html = format!(
            r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>{shop} · {job_id}</title>
  <style>
    html, body {{ margin: 0; width: 1080px; height: 1920px; background: #0a0c12; color: #fff; font-family: system-ui, sans-serif; display: grid; place-items: center; text-align: center; }}
    .card {{ padding: 64px; border: 2px solid #e50914; border-radius: 32px; background: rgba(255,255,255,0.03); }}
    h1 {{ font-size: 72px; margin: 0 0 18px; color: #f5b82e; }}
    p {{ font-size: 36px; opacity: 0.85; max-width: 820px; }}
  </style>
</head>
<body>
  <div id="composition" data-composition="main" data-fps="30" data-width="1080" data-height="1920" data-duration="5">
    <div class="card">
      <h1>{shop}</h1>
      <p>{job_id} · Starter Composition Ready for Antigravity Editing</p>
    </div>
  </div>
</body>
</html>"#,
            shop = shop.replace('<', "&lt;"),
            job_id = detail.job.job_id
        );
        std::fs::write(index_html, starter_html)?;
        Ok(())
    }

    async fn trigger_antigravity(
        &self,
        detail: &JobDetail,
        project_dir: &Path,
        output_dir: &Path,
    ) -> serde_json::Value {
        if !self.config.antigravity_auto_trigger {
            return json!({ "triggered": false, "mode": "manual" });
        }
        let (ls_addr, csrf) = match (
            self.config.antigravity_ls_address.as_ref(),
            self.config.antigravity_csrf_token.as_ref(),
        ) {
            (Some(a), Some(c)) => (a.clone(), c.clone()),
            _ => {
                if let Some(ref vault) = self.vault
                    && let Some(vc) = vault.get_antigravity_config()
                {
                    (vc.address, vc.csrf_token)
                } else {
                    return json!({
                        "triggered": false,
                        "mode": "queued_for_mcp",
                        "reason": "Antigravity not connected. Use the Connect tab in the app to set up."
                    });
                }
            }
        };

        let endpoint = format!("http://{ls_addr}/product.v1.ConversationService/CreateConversation");
        let prompt_text = format!(
            "Edit a vertical {} reel for job `{}` (user `{}`).\nShop: {} | Phone: {} | Handle: {}\nPrompt: {}\nProject Dir: {}\nOutput Dir: {}\nUse `pd-fx` MCP tools (`get_job_details`, `search_sfx_library`, `deliver_video_to_user`) + `hyperframes` + `animation-skills`.",
            detail.job.aspect_ratio,
            detail.job.job_id,
            detail.job.user_id,
            detail.brand_kit.shop_name,
            detail.brand_kit.phone,
            detail.brand_kit.handle,
            detail.job.prompt,
            project_dir.display(),
            output_dir.display(),
        );

        let payload = json!({
            "title": format!("PD-FX Reel: {} ({})", detail.brand_kit.shop_name, detail.job.job_id),
            "model": self.config.antigravity_model,
            "tags": ["pd-fx", format!("job:{}", detail.job.job_id)],
            "prompt": [{ "text": prompt_text }]
        });

        match self
            .http
            .post(endpoint)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", &csrf)
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                json!({ "triggered": true, "mode": "conversation_service", "response": body })
            }
            Ok(resp) => {
                let status = resp.status().as_u16();
                let text = resp.text().await.unwrap_or_default();
                json!({ "triggered": false, "mode": "error", "status": status, "error": text })
            }
            Err(err) => json!({ "triggered": false, "mode": "error", "error": err.to_string() }),
        }
    }

    /// Dispatch completed MP4 notifications to WhatsApp QR Sidecar and/or Meta WhatsApp Cloud API.
    pub async fn notify_delivery(&self, job: &JobRecord) {
        let Some(ref video_path) = job.output_video_path else {
            return;
        };
        if !Path::new(video_path).exists() {
            return;
        }

        // 1. WhatsApp QR Sidecar delivery
        if job.source == "whatsapp_qr" && self.config.wa_qr_enabled {
            let Some(ref to) = job.reply_to else {
                return;
            };
            let payload = json!({
                "job_id": job.job_id,
                "to": to,
                "video_path": video_path,
                "caption": format!("Your reel (*{}*) is ready!\n{}", job.job_id, job.status_message),
            });
            let raw = serde_json::to_vec(&payload).unwrap_or_default();
            let sig = sign_internal_payload(&self.config.internal_secret, &raw);
            let url = format!("{}/internal/deliver", self.config.wa_qr_bridge_url);
            match self
                .http
                .post(url)
                .header("Content-Type", "application/json")
                .header("x-pd-fx-signature", sig)
                .body(raw)
                .send()
                .await
            {
                Ok(r) => info!("WhatsApp QR delivery status for {}: {}", job.job_id, r.status()),
                Err(e) => warn!("WhatsApp QR delivery error for {}: {}", job.job_id, e),
            }
        }

        // 2. Official Meta WhatsApp Cloud API delivery (link to authenticated download MP4)
        if job.source == "whatsapp_cloud" && self.config.wa_cloud_enabled {
            if let (Some(phone_id), Some(token), Some(to)) = (
                self.config.wa_cloud_phone_number_id.as_ref(),
                self.config.wa_cloud_access_token.as_ref(),
                job.reply_to.as_ref(),
            ) {
                let download_link = format!("{}/api/jobs/{}/download", self.config.public_base_url, job.job_id);
                let url = format!("https://graph.facebook.com/v21.0/{phone_id}/messages");
                let payload = json!({
                    "messaging_product": "whatsapp",
                    "to": to,
                    "type": "video",
                    "video": {
                        "link": download_link,
                        "caption": format!("Your reel ({}) is ready!\n{}", job.job_id, job.status_message)
                    }
                });
                let _ = self.http.post(url).bearer_auth(token).json(&payload).send().await;
            }
        }
    }
}
