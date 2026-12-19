use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::config::AppConfig;
use crate::db::{BrandKit, Database};
use crate::media::{probe_media, recommended_render_profile};
use crate::sfx::search_sfx_library;
use crate::workspaces::ensure_job_workspace;

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

/// Run the native Rust MCP server over stdio (`pd-fx mcp`).
pub async fn run_mcp_stdio(config: AppConfig, db: Database) -> anyhow::Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let err_resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(json!({ "code": -32700, "message": format!("Parse error: {err}") })),
                };
                let encoded = format!("{}\n", serde_json::to_string(&err_resp)?);
                stdout.write_all(encoded.as_bytes()).await?;
                stdout.flush().await?;
                continue;
            }
        };

        // Notifications have no `id` and expect no response
        let Some(id) = req.id.clone() else {
            continue;
        };

        let resp = handle_mcp_request(&config, &db, id, &req.method, &req.params).await;
        let encoded = format!("{}\n", serde_json::to_string(&resp)?);
        stdout.write_all(encoded.as_bytes()).await?;
        stdout.flush().await?;
    }

    Ok(())
}

pub async fn handle_mcp_request(
    config: &AppConfig,
    db: &Database,
    id: Value,
    method: &str,
    params: &Value,
) -> JsonRpcResponse {
    match method {
        "initialize" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "pd-fx", "version": env!("CARGO_PKG_VERSION") }
            })),
            error: None,
        },
        "ping" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({})),
            error: None,
        },
        "tools/list" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({ "tools": mcp_tool_definitions() })),
            error: None,
        },
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let tool_result = dispatch_tool_call(config, db, name, &args).await;
            JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(tool_result),
                error: None,
            }
        }
        other => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(json!({ "code": -32601, "message": format!("Method not found: {other}") })),
        },
    }
}

pub fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "list_pending_jobs",
            "description": "List active or filtered video editing jobs across isolated multi-user workspaces.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "description": "Filter status or 'all'" },
                    "userId": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }
        },
        {
            "name": "get_job_details",
            "description": "Inspect complete job metadata, brand kit, paths, and normalized assets by slot.",
            "inputSchema": {
                "type": "object",
                "properties": { "jobId": { "type": "string" } },
                "required": ["jobId"]
            }
        },
        {
            "name": "update_job_status",
            "description": "Update job status and live progress note shown on mobile PWA / WhatsApp.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "jobId": { "type": "string" },
                    "status": { "type": "string" },
                    "statusMessage": { "type": "string" }
                },
                "required": ["jobId", "status"]
            }
        },
        {
            "name": "search_sfx_library",
            "description": "Search the curated sound effects and NCS background music library.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "kind": { "type": "string", "enum": ["sfx", "music"] },
                    "category": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }
        },
        {
            "name": "get_brand_kit",
            "description": "Read reusable user brand kit (shop name, handle, phone, address, logo).",
            "inputSchema": {
                "type": "object",
                "properties": { "userId": { "type": "string" } },
                "required": ["userId"]
            }
        },
        {
            "name": "save_brand_kit",
            "description": "Persist reusable user brand identity details across future reel jobs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "userId": { "type": "string" },
                    "shopName": { "type": "string" },
                    "tagline": { "type": "string" },
                    "phone": { "type": "string" },
                    "handle": { "type": "string" },
                    "address": { "type": "string" }
                },
                "required": ["userId"]
            }
        },
        {
            "name": "deliver_video_to_user",
            "description": "Register final MP4 in job output/, validate with ffprobe, and push notification to WhatsApp/PWA.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "jobId": { "type": "string" },
                    "outputVideoPath": { "type": "string" },
                    "summaryNote": { "type": "string" }
                },
                "required": ["jobId", "outputVideoPath"]
            }
        },
        {
            "name": "publish_live_preview",
            "description": "Stream a live preview frame (PNG/JPG) or draft clip (MP4) + progress note to connected phones in real time while editing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "jobId": { "type": "string" },
                    "previewImagePath": { "type": "string", "description": "Optional snapshot frame PNG/JPG to show in mobile preview strip" },
                    "previewVideoPath": { "type": "string", "description": "Optional draft preview MP4 to stream live on phone" },
                    "progressPercent": { "type": "integer", "minimum": 0, "maximum": 100 },
                    "statusMessage": { "type": "string" }
                },
                "required": ["jobId"]
            }
        },
        {
            "name": "get_user_memory",
            "description": "Read compact learned user editing preferences and recent edit lessons (saves tokens).",
            "inputSchema": {
                "type": "object",
                "properties": { "userId": { "type": "string" } },
                "required": ["userId"]
            }
        },
        {
            "name": "save_user_memory",
            "description": "Save a learned editing preference or style rule for a user (e.g. pacing, captions, color, music).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "userId": { "type": "string" },
                    "key": { "type": "string" },
                    "value": { "type": "string" }
                },
                "required": ["userId", "key", "value"]
            }
        }
    ])
}

async fn dispatch_tool_call(config: &AppConfig, db: &Database, name: &str, args: &Value) -> Value {
    let wrap_ok = |val: Value| -> Value {
        json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }] })
    };
    let wrap_err = |msg: String| -> Value {
        json!({ "isError": true, "content": [{ "type": "text", "text": json!({ "error": msg }).to_string() }] })
    };

    match name {
        "list_pending_jobs" => {
            let status_str = args.get("status").and_then(|v| v.as_str());
            let user_id = args.get("userId").and_then(|v| v.as_str());
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            let default_active = ["ready_for_agent", "queued", "normalizing", "editing", "pending_assets"];
            let jobs_res = match status_str {
                Some("all") => db.list_jobs(user_id, None, limit),
                Some(s) => db.list_jobs(user_id, Some(&[s]), limit),
                None => db.list_jobs(user_id, Some(&default_active), limit),
            };
            match jobs_res {
                Ok(jobs) => wrap_ok(json!({ "count": jobs.len(), "jobs": jobs })),
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "get_job_details" => {
            let job_id = args.get("jobId").and_then(|v| v.as_str()).unwrap_or("");
            match db.get_job_detail(job_id) {
                Ok(Some(detail)) => {
                    let jp = ensure_job_workspace(&config.workspaces_dir, &detail.job.user_id, &detail.job.job_id);
                    let paths = jp.map(|p| json!({
                        "jobRoot": p.job_root,
                        "inputRoot": p.input_root,
                        "normalizedDir": p.normalized_dir,
                        "previewsDir": p.previews_dir,
                        "projectDir": p.project_dir,
                        "outputDir": p.output_dir,
                    })).unwrap_or(Value::Null);
                    let compact_assets: Vec<Value> = detail.assets.iter().map(|a| {
                        let p: Value = a.media_info_json.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
                        json!({
                            "slot": a.slot,
                            "name": a.original_name,
                            "path": a.normalized_path.as_deref().unwrap_or(&a.raw_path),
                            "dur": p.get("duration_sec").cloned().unwrap_or(Value::Null),
                            "w": p.get("width").cloned().unwrap_or(Value::Null),
                            "h": p.get("height").cloned().unwrap_or(Value::Null),
                        })
                    }).collect();
                    let selected_sfx = db.list_job_sfx(&detail.job.job_id).unwrap_or_default();
                    let user_memory = db.get_compact_user_memory(&detail.job.user_id).unwrap_or(Value::Null);
                    let recommended_render = recommended_render_profile().await;
                    wrap_ok(json!({
                        "job": detail.job,
                        "brandKit": detail.brand_kit,
                        "assets": compact_assets,
                        "selected_sfx": selected_sfx,
                        "recommended_render": recommended_render,
                        "user_memory": user_memory,
                        "paths": paths
                    }))
                }
                Ok(None) => wrap_err(format!("job not found: {job_id}")),
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "get_user_memory" => {
            let uid = args.get("userId").and_then(|v| v.as_str()).unwrap_or("guest");
            match db.get_compact_user_memory(uid) {
                Ok(mem) => wrap_ok(mem),
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "save_user_memory" => {
            let uid = args.get("userId").and_then(|v| v.as_str()).unwrap_or("guest");
            let k = args.get("key").and_then(|v| v.as_str()).unwrap_or("style");
            let v = args.get("value").and_then(|v| v.as_str()).unwrap_or("");
            match db.upsert_user_memory(uid, k, v) {
                Ok(()) => wrap_ok(json!({ "ok": true, "userId": uid, "key": k })),
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "update_job_status" => {
            let job_id = args.get("jobId").and_then(|v| v.as_str()).unwrap_or("");
            let status = args.get("status").and_then(|v| v.as_str()).unwrap_or("editing");
            let msg = args.get("statusMessage").and_then(|v| v.as_str());
            match db.update_job_status(job_id, status, msg, None, None) {
                Ok(job) => {
                    notify_live_server(config, job_id, json!({ "status": job.status, "status_message": job.status_message })).await;
                    wrap_ok(json!({ "ok": true, "job": job }))
                }
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "publish_live_preview" => {
            let job_id = args.get("jobId").and_then(|v| v.as_str()).unwrap_or("");
            let job = match db.get_job(job_id) {
                Ok(Some(j)) => j,
                Ok(None) => return wrap_err(format!("job not found: {job_id}")),
                Err(e) => return wrap_err(e.to_string()),
            };
            let jp = match ensure_job_workspace(&config.workspaces_dir, &job.user_id, &job.job_id) {
                Ok(p) => p,
                Err(e) => return wrap_err(e.to_string()),
            };

            let stamp = chrono::Utc::now().timestamp_millis();
            let mut preview_urls: Vec<String> = Vec::new();
            for field in ["previewImagePath", "previewVideoPath"] {
                if let Some(src_str) = args.get(field).and_then(|v| v.as_str()) {
                    let src = Path::new(src_str);
                    if src.exists() {
                        let safe_name = crate::security::sanitize_filename(
                            src.file_name().and_then(|s| s.to_str()).unwrap_or("preview.png"),
                            "preview.png",
                        );
                        let dest_name = format!("{stamp}_{safe_name}");
                        let dest = jp.previews_dir.join(&dest_name);
                        if std::fs::copy(src, &dest).is_ok() {
                            preview_urls.push(format!("/api/jobs/{job_id}/previews/{dest_name}"));
                        }
                    }
                }
            }

            let progress = args.get("progressPercent").and_then(|v| v.as_u64());
            let status_msg = args.get("statusMessage").and_then(|v| v.as_str());
            if let Some(m) = status_msg {
                let _ = db.update_job_status(job_id, "editing", Some(m), None, None);
            }
            notify_live_server(
                config,
                job_id,
                json!({
                    "kind": "preview",
                    "progress_percent": progress,
                    "status_message": status_msg,
                    "preview_urls": preview_urls
                }),
            )
            .await;

            wrap_ok(json!({ "ok": true, "jobId": job_id, "previewUrls": preview_urls, "progressPercent": progress }))
        }
        "search_sfx_library" => {
            let q = args.get("query").and_then(|v| v.as_str());
            let kind = args.get("kind").and_then(|v| v.as_str());
            let cat = args.get("category").and_then(|v| v.as_str());
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(25) as usize;
            let res = search_sfx_library(&config.sfx_dir, q, kind, cat, limit);
            wrap_ok(serde_json::to_value(res).unwrap_or_default())
        }
        "get_brand_kit" => {
            let uid = args.get("userId").and_then(|v| v.as_str()).unwrap_or("guest");
            match db.get_brand_kit(uid) {
                Ok(kit) => wrap_ok(serde_json::to_value(kit).unwrap_or_default()),
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "save_brand_kit" => {
            let uid = args.get("userId").and_then(|v| v.as_str()).unwrap_or("guest");
            let mut cur = db.get_brand_kit(uid).unwrap_or(BrandKit {
                user_id: uid.into(),
                shop_name: String::new(),
                tagline: String::new(),
                phone: String::new(),
                handle: String::new(),
                address: String::new(),
                primary_color: "#e50914".into(),
                accent_color: "#f5b82e".into(),
                default_styles: vec!["vox".into(), "breakdown".into(), "graph".into(), "map-route".into()],
                logo_path: None,
                updated_at: String::new(),
            });
            if let Some(s) = args.get("shopName").and_then(|v| v.as_str()) { cur.shop_name = s.into(); }
            if let Some(s) = args.get("tagline").and_then(|v| v.as_str()) { cur.tagline = s.into(); }
            if let Some(s) = args.get("phone").and_then(|v| v.as_str()) { cur.phone = s.into(); }
            if let Some(s) = args.get("handle").and_then(|v| v.as_str()) { cur.handle = s.into(); }
            if let Some(s) = args.get("address").and_then(|v| v.as_str()) { cur.address = s.into(); }
            match db.upsert_brand_kit(&cur) {
                Ok(saved) => wrap_ok(json!({ "ok": true, "brandKit": saved })),
                Err(e) => wrap_err(e.to_string()),
            }
        }
        "deliver_video_to_user" => {
            let job_id = args.get("jobId").and_then(|v| v.as_str()).unwrap_or("");
            let src_str = args.get("outputVideoPath").and_then(|v| v.as_str()).unwrap_or("");
            let note = args.get("summaryNote").and_then(|v| v.as_str()).unwrap_or("Final reel exported and ready.");
            let src = Path::new(src_str);
            if !src.exists() {
                return wrap_err(format!("output video does not exist: {src_str}"));
            }
            let job = match db.get_job(job_id) {
                Ok(Some(j)) => j,
                Ok(None) => return wrap_err(format!("job not found: {job_id}")),
                Err(e) => return wrap_err(e.to_string()),
            };
            let jp = match ensure_job_workspace(&config.workspaces_dir, &job.user_id, &job.job_id) {
                Ok(p) => p,
                Err(e) => return wrap_err(e.to_string()),
            };
            let dest = if src.starts_with(&jp.output_dir) {
                src.to_path_buf()
            } else {
                let d = jp.output_dir.join(src.file_name().unwrap_or_default());
                if let Err(e) = std::fs::copy(src, &d) {
                    return wrap_err(format!("copy error: {e}"));
                }
                d
            };
            let probe = probe_media(&dest).await;
            let dest_str = dest.display().to_string();
            let updated = match db.update_job_status(job_id, "completed", Some(note), Some(&dest_str), None) {
                Ok(u) => u,
                Err(e) => return wrap_err(e.to_string()),
            };
            let _ = db.record_edit_history(&updated.user_id, job_id, &format!("Completed: {note}"));
            // Ping live `pd-fx serve` daemon if running so WhatsApp QR / Cloud / SSE push immediately
            notify_internal(config, &format!("/api/internal/delivered/{job_id}"), json!({ "summaryNote": note })).await;

            wrap_ok(json!({
                "ok": true,
                "job": updated,
                "probe": probe,
                "downloadUrl": format!("{}/api/jobs/{}/download", config.public_base_url, job_id)
            }))
        }
        other => wrap_err(format!("unknown tool: {other}")),
    }
}

async fn notify_live_server(config: &AppConfig, job_id: &str, payload: Value) {
    notify_internal(config, &format!("/api/internal/preview/{job_id}"), payload).await;
}

async fn notify_internal(config: &AppConfig, path_suffix: &str, payload: Value) {
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{}{}", config.port, path_suffix);
    let raw = payload.to_string().into_bytes();
    let sig = crate::security::sign_internal_payload(&config.internal_secret, &raw);
    let _ = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("x-pd-fx-signature", sig)
        .body(raw)
        .send()
        .await;
}
