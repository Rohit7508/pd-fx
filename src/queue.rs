use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::db::{Database, JobDetail, JobRecord};
use crate::media::normalize_asset_file;
use crate::security::sign_internal_payload;
use crate::workspaces::ensure_job_workspace;

#[derive(Clone)]
pub struct JobCoordinator {
    pub config: AppConfig,
    pub db: Database,
    pub http: reqwest::Client,
    render_slots: Arc<Semaphore>,
}

impl JobCoordinator {
    pub fn new(config: AppConfig, db: Database) -> Self {
        let permits = config.max_concurrent_renders.max(1);
        Self {
            config,
            db,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .expect("reqwest client"),
            render_slots: Arc::new(Semaphore::new(permits)),
        }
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
        self.db.update_job_status(
            job_id,
            "normalizing",
            Some("Normalizing uploaded media into BT.709 1080x1920 SDR..."),
            None,
            None,
        )?;

        for asset in &detail.assets {
            if let Some(ref existing) = asset.normalized_path
                && Path::new(existing).exists()
            {
                continue;
            }
            let raw = Path::new(&asset.raw_path);
            let (norm_path, probe) =
                normalize_asset_file(&asset.slot, raw, &jp.normalized_dir, self.config.auto_ingest_ffmpeg).await;
            let probe_json = serde_json::to_string(&probe)?;
            self.db
                .update_asset_normalized(&asset.id, &norm_path.display().to_string(), Some(&probe_json))?;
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

        self.db.update_job_status(
            job_id,
            next_status,
            Some(status_msg),
            None,
            Some(&trigger_res.to_string()),
        )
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
        let (Some(ls_addr), Some(csrf)) = (
            self.config.antigravity_ls_address.as_ref(),
            self.config.antigravity_csrf_token.as_ref(),
        ) else {
            return json!({
                "triggered": false,
                "mode": "queued_for_mcp",
                "reason": "ANTIGRAVITY_LS_ADDRESS / CSRF_TOKEN not set; polling via `pd-fx mcp` works seamlessly."
            });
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
            .header("x-antigravity-csrf-token", csrf)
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
