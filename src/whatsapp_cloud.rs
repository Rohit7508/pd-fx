use std::path::Path;

use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::config::AppConfig;
use crate::queue::JobCoordinator;
use crate::security::{sanitize_filename, sanitize_id, validate_media_magic};
use crate::workspaces::ensure_job_workspace;

/// Determine upload slot from WhatsApp caption tags or message type.
pub fn infer_whatsapp_slot(caption: &str, msg_type: &str) -> &'static str {
    let lower = caption.to_ascii_lowercase();
    if lower.contains("#meme") {
        return "meme";
    }
    if lower.contains("#logo") {
        return "logo";
    }
    if lower.contains("#ref") {
        return "references";
    }
    if lower.contains("#shop") || lower.contains("#product") {
        return "shop_images";
    }
    if lower.contains("#main") {
        return "main";
    }
    match msg_type {
        "video" => "main",
        "image" => "shop_images",
        "audio" => "audio",
        _ => "references",
    }
}

/// Handle an incoming Meta WhatsApp Cloud API webhook payload cleanly in pure Rust.
pub async fn handle_cloud_webhook(coordinator: &JobCoordinator, payload: &Value) -> anyhow::Result<usize> {
    let mut processed = 0usize;
    let Some(entries) = payload.get("entry").and_then(|v| v.as_array()) else {
        return Ok(0);
    };

    for entry in entries {
        let Some(changes) = entry.get("changes").and_then(|v| v.as_array()) else {
            continue;
        };
        for change in changes {
            let value = change.get("value").unwrap_or(&Value::Null);
            let Some(messages) = value.get("messages").and_then(|v| v.as_array()) else {
                continue;
            };
            for msg in messages {
                if handle_single_cloud_message(coordinator, msg).await.is_ok() {
                    processed += 1;
                }
            }
        }
    }
    Ok(processed)
}

async fn handle_single_cloud_message(coordinator: &JobCoordinator, msg: &Value) -> anyhow::Result<()> {
    let from = msg.get("from").and_then(|v| v.as_str()).unwrap_or("unknown");
    let user_id = sanitize_id(&format!("wa_{from}"), "wa_guest");
    let msg_type = msg.get("type").and_then(|v| v.as_str()).unwrap_or("text");

    // Pick existing pending draft for this WhatsApp user, or create a new one
    let active_job = coordinator
        .db
        .list_jobs(Some(&user_id), Some(&["pending_assets"]), 1)?
        .into_iter()
        .next();

    let job = match active_job {
        Some(j) => j,
        None => coordinator.db.create_job(
            &user_id,
            "whatsapp_cloud",
            Some(from),
            "",
            "9:16",
            "cinematic-multi-template",
        )?,
    };

    if msg_type == "text" {
        let body = msg
            .get("text")
            .and_then(|t| t.get("body"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let lower = body.to_ascii_lowercase();

        if lower == "go" || lower.starts_with("go ") || lower == "edit" || lower.starts_with("edit ") {
            let extra = body.splitn(2, ' ').nth(1).unwrap_or("").trim();
            if !extra.is_empty() {
                let merged = if job.prompt.is_empty() {
                    extra.to_string()
                } else {
                    format!("{}\n{extra}", job.prompt)
                };
                coordinator.db.set_job_prompt(&job.job_id, &merged)?;
            }
            coordinator.spawn_process_job(job.job_id);
        } else if !body.is_empty() {
            let merged = if job.prompt.is_empty() {
                body.to_string()
            } else {
                format!("{}\n{body}", job.prompt)
            };
            coordinator.db.set_job_prompt(&job.job_id, &merged)?;
        }
        return Ok(());
    }

    // Media message (video, image, audio, document)
    let media_obj = msg.get(msg_type);
    if let Some(media_id) = media_obj.and_then(|m| m.get("id")).and_then(|v| v.as_str()) {
        let caption = media_obj
            .and_then(|m| m.get("caption"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let orig_name = media_obj
            .and_then(|m| m.get("filename"))
            .and_then(|v| v.as_str())
            .unwrap_or(match msg_type {
                "video" => "wa_video.mp4",
                "image" => "wa_image.jpg",
                "audio" => "wa_audio.ogg",
                _ => "wa_file.bin",
            });
        let slot = infer_whatsapp_slot(caption, msg_type);

        if let Some(saved_path) = download_cloud_media(&coordinator.config, &coordinator.http, media_id, &job.user_id, &job.job_id, slot, orig_name).await? {
            coordinator.db.add_job_asset(
                &job.job_id,
                slot,
                orig_name,
                &saved_path,
                false,
            )?;
            if !caption.trim().is_empty() {
                let merged = if job.prompt.is_empty() {
                    caption.trim().to_string()
                } else {
                    format!("{}\n{}", job.prompt, caption.trim())
                };
                coordinator.db.set_job_prompt(&job.job_id, &merged)?;
            }
        }
    }

    Ok(())
}

async fn download_cloud_media(
    config: &AppConfig,
    http: &reqwest::Client,
    media_id: &str,
    user_id: &str,
    job_id: &str,
    slot: &str,
    orig_name: &str,
) -> anyhow::Result<Option<String>> {
    let Some(ref token) = config.wa_cloud_access_token else {
        return Ok(None);
    };

    let meta_url = format!("https://graph.facebook.com/v21.0/{media_id}");
    let meta: Value = http.get(&meta_url).bearer_auth(token).send().await?.json().await?;
    let Some(download_url) = meta.get("url").and_then(|v| v.as_str()) else {
        return Ok(None);
    };

    let resp = http.get(download_url).bearer_auth(token).send().await?;
    let bytes = resp.bytes().await?;
    let safe_name = sanitize_filename(orig_name, "media.bin");
    validate_media_magic(&bytes, &safe_name).map_err(|e| anyhow::anyhow!(e))?;

    let jp = ensure_job_workspace(&config.workspaces_dir, user_id, job_id)?;
    let dest = jp
        .input_root
        .join(slot)
        .join(format!("{}_{}", chrono::Utc::now().timestamp_millis(), safe_name));
    let mut f = tokio::fs::File::create(&dest).await?;
    f.write_all(&bytes).await?;
    f.flush().await?;
    Ok(Some(Path::new(&dest).display().to_string()))
}
