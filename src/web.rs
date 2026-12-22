use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncWriteExt, BufWriter};
use tower_http::cors::CorsLayer;

use crate::cloud::{R2Client, R2Config};
use crate::config::AppConfig;
use crate::db::BrandKit;
use crate::queue::JobCoordinator;
use crate::security::{
    constant_time_eq, sanitize_filename, sanitize_id, validate_media_magic, verify_meta_signature,
    RateLimiter,
};
use crate::sfx::search_sfx_library;
use crate::vault::EncryptedVault;
use crate::whatsapp_cloud::handle_cloud_webhook;
use crate::workspaces::{ensure_job_workspace, normalize_slot, user_brand_logo_dir};

const PWA_HTML: &str = include_str!("pwa.html");

#[derive(Clone)]
pub struct AppState {
    pub coordinator: JobCoordinator,
    pub vault: Arc<EncryptedVault>,
    pub rate_limiter: Arc<RateLimiter>,
    pub r2: Option<Arc<R2Client>>,
}

pub fn build_router(config: AppConfig, coordinator: JobCoordinator) -> Router {
    let limit_bytes = config.max_upload_bytes.max(10 * 1024 * 1024);
    let vault = EncryptedVault::open(&config.workspaces_dir, &config.internal_secret)
        .expect("encrypted vault init");
    let r2 = R2Config::from_env().map(|c| Arc::new(R2Client::new(c)));
    let vault = Arc::new(vault);
    let mut coordinator = coordinator;
    coordinator.vault = Some(Arc::clone(&vault));
    let state = AppState {
        coordinator,
        vault,
        rate_limiter: Arc::new(RateLimiter::new(config.rate_limit_per_min)),
        r2,
    };

    Router::new()
        .route("/", get(serve_pwa))
        .route("/favicon.ico", get(serve_favicon))
        .route("/manifest.webmanifest", get(serve_manifest))
        .route("/health", get(health_handler))
        .route("/api/network-info", get(network_info_handler))
        .route("/api/sfx", get(sfx_handler))
        .route("/api/sfx/upload", post(sfx_upload_handler))
        .route("/api/sfx/file/{kind}/{name}", get(sfx_file_handler))
        .route("/api/settings/vault", get(vault_status_handler))
        .route("/api/settings/vault/check", post(vault_check_handler))
        .route("/api/settings/vault/rotate", post(vault_rotate_handler))
        .route("/api/users/{user_id}/brand-kit", get(get_brand_kit_handler).post(save_brand_kit_handler))
        .route("/api/users/{user_id}/memory", get(get_user_memory_handler).post(save_user_memory_handler))
        .route("/api/users/{user_id}/memory/{key}", axum::routing::delete(delete_user_memory_handler))
        .route("/api/jobs", get(list_jobs_handler).post(create_job_handler))
        .route("/api/jobs/init", post(init_job_fast_handler))
        .route("/api/jobs/{job_id}/assets", post(upload_job_asset_fast_handler))
        .route("/api/jobs/{job_id}/start", post(start_job_fast_handler))
        .route("/api/jobs/{job_id}", get(get_job_handler))
        .route("/api/jobs/{job_id}/events", get(job_events_sse_handler))
        .route("/api/jobs/{job_id}/previews", get(list_previews_handler))
        .route("/api/jobs/{job_id}/previews/{filename}", get(serve_preview_file_handler))
        .route("/api/jobs/{job_id}/command", post(remote_command_handler))
        .route("/api/jobs/{job_id}/download", get(download_job_handler))
        .route("/api/internal/whatsapp-qr/ingest", post(qr_bridge_ingest_handler))
        .route("/api/internal/preview/{job_id}", post(internal_preview_handler))
        .route("/api/internal/delivered/{job_id}", post(internal_delivered_handler))
        .route("/api/cloud/status", get(cloud_status_handler))
        .route("/api/cloud/list", get(cloud_list_handler))
        .route("/api/cloud/upload", post(cloud_upload_handler))
        .route("/api/cloud/download", post(cloud_download_handler))
        .route("/api/cloud/delete", post(cloud_delete_handler))
        .route("/api/settings/antigravity", get(antigravity_status_handler))
        .route("/api/settings/antigravity/detect", post(antigravity_detect_handler))
        .route("/api/settings/antigravity/test", post(antigravity_test_handler))
        .route("/api/settings/antigravity/save", post(antigravity_save_handler))
        .route("/api/templates", get(templates_list_handler))
        .route("/api/templates/{name}", get(templates_serve_handler))
        .route("/webhooks/whatsapp", get(wa_cloud_verify_handler).post(wa_cloud_webhook_handler))
        .layer(DefaultBodyLimit::max(limit_bytes))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

fn check_rate_limit(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let key = headers
        .get("cf-connecting-ip")
        .or_else(|| headers.get("x-forwarded-for"))
        .or_else(|| headers.get("x-real-ip"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local");
    if !state.rate_limiter.allow(key) {
        return Err((StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": "rate limit exceeded" }))));
    }
    Ok(())
}

fn check_api_auth(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let Some(ref expected) = state.coordinator.config.api_token else {
        return Ok(());
    };
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");
    if constant_time_eq(expected, provided) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))))
    }
}

fn check_internal_sig(state: &AppState, headers: &HeaderMap, body: &[u8]) -> Result<(), StatusCode> {
    let sig = headers
        .get("x-pd-fx-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let expected = crate::security::sign_internal_payload(&state.coordinator.config.internal_secret, body);
    if constant_time_eq(&expected, sig) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn serve_pwa() -> Html<&'static str> {
    Html(PWA_HTML)
}

async fn serve_favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="16" fill="#e50914"/><text x="50%" y="54%" dominant-baseline="middle" text-anchor="middle" fill="#fff" font-family="system-ui,sans-serif" font-weight="900" font-size="28">PD</text></svg>"##,
    )
}

async fn serve_manifest() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/manifest+json; charset=utf-8")],
        r##"{"name":"PD-FX AI Reel Studio","short_name":"PD-FX","start_url":"/","display":"standalone","background_color":"#0a0c10","theme_color":"#e50914"}"##,
    )
}

async fn health_handler(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = &state.coordinator.config;
    Json(json!({
        "ok": true,
        "engine": "pd-fx-rust",
        "version": env!("CARGO_PKG_VERSION"),
        "sfx_library_available": cfg.sfx_dir.exists(),
        "wa_qr_enabled": cfg.wa_qr_enabled,
        "wa_cloud_enabled": cfg.wa_cloud_enabled,
        "auto_ingest_ffmpeg": cfg.auto_ingest_ffmpeg
    }))
}

#[derive(Deserialize)]
struct SfxQuery {
    q: Option<String>,
    kind: Option<String>,
    category: Option<String>,
    limit: Option<usize>,
}

async fn sfx_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SfxQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let res = search_sfx_library(
        &state.coordinator.config.sfx_dir,
        q.q.as_deref(),
        q.kind.as_deref(),
        q.category.as_deref(),
        q.limit.unwrap_or(30),
    );
    Ok(Json(serde_json::to_value(res).unwrap_or_default()))
}

async fn get_brand_kit_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<String>,
) -> Result<Json<BrandKit>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let kit = state
        .coordinator
        .db
        .get_brand_kit(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    Ok(Json(kit))
}

#[derive(Deserialize)]
struct SaveBrandInput {
    shop_name: Option<String>,
    tagline: Option<String>,
    phone: Option<String>,
    handle: Option<String>,
    address: Option<String>,
    primary_color: Option<String>,
    accent_color: Option<String>,
}

async fn save_brand_kit_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<String>,
    Json(input): Json<SaveBrandInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let mut cur = state
        .coordinator
        .db
        .get_brand_kit(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    if let Some(v) = input.shop_name { cur.shop_name = v; }
    if let Some(v) = input.tagline { cur.tagline = v; }
    if let Some(v) = input.phone { cur.phone = v; }
    if let Some(v) = input.handle { cur.handle = v; }
    if let Some(v) = input.address { cur.address = v; }
    if let Some(v) = input.primary_color { cur.primary_color = v; }
    if let Some(v) = input.accent_color { cur.accent_color = v; }

    let saved = state
        .coordinator
        .db
        .upsert_brand_kit(&cur)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    Ok(Json(json!({ "ok": true, "brandKit": saved })))
}

#[derive(Deserialize)]
struct ListJobsQuery {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
}

async fn list_jobs_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListJobsQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let jobs = state
        .coordinator
        .db
        .list_jobs(
            q.user_id.as_deref(),
            q.status.as_deref().map(|s| vec![s]).as_deref(),
            q.limit.unwrap_or(50),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    Ok(Json(json!({ "count": jobs.len(), "jobs": jobs })))
}

async fn get_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let detail = state
        .coordinator
        .db
        .get_job_detail(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    match detail {
        Some(d) => Ok(Json(serde_json::to_value(d).unwrap_or_default())),
        None => Err((StatusCode::NOT_FOUND, Json(json!({ "error": "job not found" })))),
    }
}

async fn create_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    check_rate_limit(&state, &headers)?;
    check_api_auth(&state, &headers)?;

    let mut fields: HashMap<String, String> = HashMap::new();
    struct PendingFile {
        slot: &'static str,
        orig_name: String,
        temp_path: std::path::PathBuf,
    }
    let mut uploaded: Vec<PendingFile> = Vec::new();

    let tmp_root = std::env::temp_dir().join(format!("pd_fx_up_{}", uuid::Uuid::new_v4().simple()));
    let _ = tokio::fs::create_dir_all(&tmp_root).await;

    while let Ok(Some(mut field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("references").to_string();
        if let Some(fname) = field.file_name().map(ToString::to_string) {
            let safe_name = sanitize_filename(&fname, "upload.bin");
            let slot = normalize_slot(&name);
            let temp_path = tmp_root.join(format!("{}_{}", uuid::Uuid::new_v4().simple(), safe_name));
            let file = tokio::fs::File::create(&temp_path)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
            let mut writer = BufWriter::with_capacity(1024 * 1024, file);

            let mut magic_buf: Vec<u8> = Vec::with_capacity(64);
            while let Ok(Some(chunk)) = field.chunk().await {
                if magic_buf.len() < 64 {
                    let take = (64 - magic_buf.len()).min(chunk.len());
                    magic_buf.extend_from_slice(&chunk[..take]);
                }
                writer
                    .write_all(&chunk)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
            }
            let _ = writer.flush().await;

            if !magic_buf.is_empty()
                && let Err(reason) = validate_media_magic(&magic_buf, &safe_name)
            {
                let _ = tokio::fs::remove_dir_all(&tmp_root).await;
                return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))));
            }
            uploaded.push(PendingFile {
                slot,
                orig_name: safe_name,
                temp_path,
            });
        } else if let Ok(txt) = field.text().await {
            fields.insert(name, txt);
        }
    }

    let user_id = sanitize_id(fields.get("userId").map(String::as_str).unwrap_or("guest"), "guest");
    let mut brand = state
        .coordinator
        .db
        .get_brand_kit(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    if fields.contains_key("shopName")
        || fields.contains_key("phone")
        || fields.contains_key("handle")
        || fields.contains_key("address")
    {
        if let Some(v) = fields.get("shopName").filter(|s| !s.trim().is_empty()) { brand.shop_name = v.clone(); }
        if let Some(v) = fields.get("phone").filter(|s| !s.trim().is_empty()) { brand.phone = v.clone(); }
        if let Some(v) = fields.get("handle").filter(|s| !s.trim().is_empty()) { brand.handle = v.clone(); }
        if let Some(v) = fields.get("address").filter(|s| !s.trim().is_empty()) { brand.address = v.clone(); }
        brand = state
            .coordinator
            .db
            .upsert_brand_kit(&brand)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    }

    let job = state
        .coordinator
        .db
        .create_job(
            &user_id,
            fields.get("source").map(String::as_str).unwrap_or("web_pwa"),
            None,
            fields.get("prompt").map(String::as_str).unwrap_or(""),
            fields.get("aspectRatio").map(String::as_str).unwrap_or("9:16"),
            fields.get("stylePack").map(String::as_str).unwrap_or("cinematic-multi-template"),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let jp = ensure_job_workspace(&state.coordinator.config.workspaces_dir, &job.user_id, &job.job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    // Inherit saved brand logo if any
    if let Some(ref saved_logo) = brand.logo_path
        && Path::new(saved_logo).exists()
    {
        let fname = Path::new(saved_logo)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("logo.jpg");
        let dest = jp.input_root.join("logo").join(fname);
        if tokio::fs::copy(saved_logo, &dest).await.is_ok() {
            let _ = state.coordinator.db.add_job_asset(
                &job.job_id,
                "logo",
                fname,
                &dest.display().to_string(),
                true,
            );
        }
    }

    // Move verified uploads into typed slot dirs
    for item in uploaded {
        let dest = jp
            .input_root
            .join(item.slot)
            .join(format!("{}_{}", chrono::Utc::now().timestamp_millis(), item.orig_name));
        if tokio::fs::copy(&item.temp_path, &dest).await.is_ok() {
            let _ = state.coordinator.db.add_job_asset(
                &job.job_id,
                item.slot,
                &item.orig_name,
                &dest.display().to_string(),
                false,
            );
            if item.slot == "logo"
                && let Ok(logo_dir) = user_brand_logo_dir(&state.coordinator.config.workspaces_dir, &job.user_id)
            {
                let brand_logo_dest = logo_dir.join(&item.orig_name);
                if tokio::fs::copy(&dest, &brand_logo_dest).await.is_ok() {
                    brand.logo_path = Some(brand_logo_dest.display().to_string());
                    let _ = state.coordinator.db.upsert_brand_kit(&brand);
                }
            }
        }
    }
    let _ = tokio::fs::remove_dir_all(&tmp_root).await;

    state.coordinator.spawn_process_job(job.job_id.clone());
    let detail = state.coordinator.db.get_job_detail(&job.job_id).ok().flatten();
    Ok((StatusCode::CREATED, Json(json!({ "ok": true, "job": job, "detail": detail }))))
}

async fn download_job_handler(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let job = state
        .coordinator
        .db
        .get_job(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "error": "job not found" }))))?;

    let Some(path_str) = job.output_video_path else {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "error": "final MP4 not ready yet" }))));
    };
    let bytes = tokio::fs::read(&path_str)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, Json(json!({ "error": "output MP4 missing on disk" }))))?;
    let fname = Path::new(&path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("final-reel.mp4")
        .to_string();

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{fname}\""),
        )
        .body(Body::from(bytes))
        .unwrap())
}

#[derive(Deserialize)]
struct QrIngestPayload {
    user_id: String,
    reply_to: String,
    action: String, // "asset" | "prompt" | "go" | "brand"
    slot: Option<String>,
    file_path: Option<String>,
    original_name: Option<String>,
    text: Option<String>,
}

async fn qr_bridge_ingest_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_internal_sig(&state, &headers, &body).map_err(|s| (s, Json(json!({ "error": "invalid internal signature" }))))?;
    let payload: QrIngestPayload =
        serde_json::from_slice(&body).map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;

    let uid = sanitize_id(&payload.user_id, "wa_user");
    let active_draft = state
        .coordinator
        .db
        .list_jobs(Some(&uid), Some(&["pending_assets"]), 1)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?
        .into_iter()
        .next();

    let job = match active_draft {
        Some(j) => j,
        None => state
            .coordinator
            .db
            .create_job(&uid, "whatsapp_qr", Some(&payload.reply_to), "", "9:16", "cinematic-multi-template")
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?,
    };

    match payload.action.as_str() {
        "brand" => {
            if let Some(txt) = payload.text {
                let parts: Vec<&str> = txt.split('|').map(str::trim).collect();
                let mut cur = state.coordinator.db.get_brand_kit(&uid).unwrap();
                if let Some(v) = parts.first().filter(|s| !s.is_empty()) { cur.shop_name = (*v).into(); }
                if let Some(v) = parts.get(1).filter(|s| !s.is_empty()) { cur.phone = (*v).into(); }
                if let Some(v) = parts.get(2).filter(|s| !s.is_empty()) { cur.handle = (*v).into(); }
                if let Some(v) = parts.get(3).filter(|s| !s.is_empty()) { cur.address = (*v).into(); }
                let saved = state.coordinator.db.upsert_brand_kit(&cur).unwrap();
                return Ok(Json(json!({ "ok": true, "job_id": job.job_id, "brand_kit": saved })));
            }
        }
        "asset" => {
            if let (Some(src_str), Some(orig)) = (payload.file_path, payload.original_name) {
                let slot = normalize_slot(payload.slot.as_deref().unwrap_or("references"));
                let safe_orig = sanitize_filename(&orig, "wa_asset.bin");
                let jp = ensure_job_workspace(&state.coordinator.config.workspaces_dir, &uid, &job.job_id)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
                let bytes = tokio::fs::read(&src_str)
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;
                if let Err(reason) = validate_media_magic(&bytes, &safe_orig) {
                    return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))));
                }
                let dest = jp
                    .input_root
                    .join(slot)
                    .join(format!("{}_{}", chrono::Utc::now().timestamp_millis(), safe_orig));
                tokio::fs::write(&dest, &bytes).await.unwrap();
                let _ = state.coordinator.db.add_job_asset(
                    &job.job_id,
                    slot,
                    &safe_orig,
                    &dest.display().to_string(),
                    false,
                );
                return Ok(Json(json!({ "ok": true, "job_id": job.job_id, "slot": slot })));
            }
        }
        "prompt" => {
            if let Some(txt) = payload.text {
                let merged = if job.prompt.is_empty() { txt } else { format!("{}\n{txt}", job.prompt) };
                let _ = state.coordinator.db.set_job_prompt(&job.job_id, &merged);
            }
        }
        "go" => {
            if let Some(txt) = payload.text
                && !txt.trim().is_empty()
            {
                let merged = if job.prompt.is_empty() { txt } else { format!("{}\n{txt}", job.prompt) };
                let _ = state.coordinator.db.set_job_prompt(&job.job_id, &merged);
            }
            state.coordinator.spawn_process_job(job.job_id.clone());
            return Ok(Json(json!({ "ok": true, "job_id": job.job_id, "queued": true })));
        }
        _ => {}
    }

    Ok(Json(json!({ "ok": true, "job_id": job.job_id })))
}

async fn internal_delivered_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, StatusCode> {
    check_internal_sig(&state, &headers, &body)?;
    if let Ok(Some(job)) = state.coordinator.db.get_job(&job_id) {
        state.coordinator.emit_event(
            &job_id,
            "completed",
            json!({ "status": job.status, "status_message": job.status_message, "output_video_path": job.output_video_path }),
        );
        state.coordinator.notify_delivery(&job).await;
    }
    Ok(Json(json!({ "ok": true, "job_id": job_id })))
}

async fn internal_preview_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, StatusCode> {
    check_internal_sig(&state, &headers, &body)?;
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    state.coordinator.emit_event(&job_id, "preview", val);
    Ok(Json(json!({ "ok": true, "job_id": job_id })))
}

async fn job_events_sse_handler(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.coordinator.events_tx.subscribe();
    let stream = futures_util::stream::unfold((rx, job_id), |(mut rx, target_id)| async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg)
                        && val.get("job_id").and_then(|v| v.as_str()) == Some(target_id.as_str())
                    {
                        return Some((Ok(Event::default().data(msg)), (rx, target_id)));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn list_previews_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let job = state
        .coordinator
        .db
        .get_job(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "error": "job not found" }))))?;
    let jp = ensure_job_workspace(&state.coordinator.config.workspaces_dir, &job.user_id, &job.job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let mut files: Vec<serde_json::Value> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&jp.previews_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
                let kind = if ext == "mp4" || ext == "webm" { "video" } else { "image" };
                files.push(json!({
                    "name": name,
                    "kind": kind,
                    "url": format!("/api/jobs/{}/previews/{}", job.job_id, name)
                }));
            }
        }
    }
    files.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    let logs = state.coordinator.db.list_job_logs(&job.job_id, 25).unwrap_or_default();
    Ok(Json(json!({ "job_id": job.job_id, "previews": files, "logs": logs })))
}

async fn serve_preview_file_handler(
    State(state): State<AppState>,
    AxumPath((job_id, filename)): AxumPath<(String, String)>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let safe_name = sanitize_filename(&filename, "missing.bin");
    if safe_name != filename {
        return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid preview filename" }))));
    }
    let job = state
        .coordinator
        .db
        .get_job(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "error": "job not found" }))))?;
    let jp = ensure_job_workspace(&state.coordinator.config.workspaces_dir, &job.user_id, &job.job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let target = jp.previews_dir.join(&safe_name);
    let bytes = tokio::fs::read(&target)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, Json(json!({ "error": "preview file not found" }))))?;
    let ct = if safe_name.ends_with(".mp4") {
        "video/mp4"
    } else if safe_name.ends_with(".png") {
        "image/png"
    } else {
        "image/jpeg"
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .body(Body::from(bytes))
        .unwrap())
}

#[derive(Deserialize)]
struct RemoteCommandBody {
    action: String, // "revise" | "open_hyperframes_app" | "start_player"
    text: Option<String>,
    port: Option<u16>,
}

async fn remote_command_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
    Json(body): Json<RemoteCommandBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    match body.action.as_str() {
        "revise" | "resume" => {
            let cmd = if body.action == "resume" {
                body.text
                    .unwrap_or_else(|| "Continue editing this reel cleanly from saved assets & user memory after account switch.".into())
            } else {
                body.text.unwrap_or_default().trim().to_string()
            };
            if cmd.is_empty() {
                return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "command text is required" }))));
            }
            let res = state
                .coordinator
                .trigger_antigravity_revision(&job_id, &cmd)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
            Ok(Json(json!({ "ok": true, "result": res })))
        }
        "open_hyperframes_app" => {
            let res = state
                .coordinator
                .open_in_hyperframes_app(&job_id)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
            Ok(Json(res))
        }
        "start_player" => {
            let res = state
                .coordinator
                .start_hyperframes_player(&job_id, body.port.unwrap_or(3003))
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;
            Ok(Json(res))
        }
        other => Err((StatusCode::BAD_REQUEST, Json(json!({ "error": format!("unknown remote action: {other}") })))),
    }
}

#[derive(Deserialize)]
struct WaVerifyQuery {
    #[serde(rename = "hub.mode")]
    mode: Option<String>,
    #[serde(rename = "hub.verify_token")]
    verify_token: Option<String>,
    #[serde(rename = "hub.challenge")]
    challenge: Option<String>,
}

async fn wa_cloud_verify_handler(
    State(state): State<AppState>,
    Query(q): Query<WaVerifyQuery>,
) -> Result<String, StatusCode> {
    if q.mode.as_deref() == Some("subscribe")
        && let Some(token) = q.verify_token.as_deref()
        && constant_time_eq(&state.coordinator.config.wa_cloud_verify_token, token)
    {
        return Ok(q.challenge.unwrap_or_default());
    }
    Err(StatusCode::FORBIDDEN)
}

async fn wa_cloud_webhook_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if let Some(ref secret) = state.coordinator.config.wa_cloud_app_secret {
        let sig = headers
            .get("x-hub-signature-256")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !verify_meta_signature(secret, sig, &body) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }
    let val: serde_json::Value = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let processed = handle_cloud_webhook(&state.coordinator, &val)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(json!({ "ok": true, "processed": processed })))
}

async fn sfx_file_handler(
    State(state): State<AppState>,
    AxumPath((kind, name)): AxumPath<(String, String)>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let folder = match kind.as_str() {
        "music" => "music",
        _ => "sfx",
    };
    let safe_name = sanitize_filename(&name, "invalid.mp3");
    if safe_name != name {
        return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid sfx filename" }))));
    }
    let base_dir = state.coordinator.config.sfx_dir.join(folder);
    let mut candidate = base_dir.join(&safe_name);
    if !candidate.exists()
        && let Ok(entries) = std::fs::read_dir(&base_dir)
    {
        for entry in entries.flatten() {
            let p = entry.path().join(&safe_name);
            if p.is_file() {
                candidate = p;
                break;
            }
        }
    }
    let bytes = tokio::fs::read(&candidate)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, Json(json!({ "error": "sfx file not found" }))))?;
    let ct = if safe_name.ends_with(".wav") { "audio/wav" } else { "audio/mpeg" };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .body(Body::from(bytes))
        .unwrap())
}

async fn vault_status_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    Ok(Json(json!({
        "ok": true,
        "encryption": "ChaCha20-Poly1305",
        "key_fingerprint": state.vault.transport_key_fingerprint(),
        "providers": state.vault.list_masked_statuses()
    })))
}

async fn vault_check_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let providers = state.vault.check_live_balances(&state.coordinator.http).await;
    Ok(Json(json!({ "ok": true, "providers": providers })))
}

#[derive(Deserialize)]
struct RotateTokenBody {
    provider_id: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

async fn vault_rotate_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RotateTokenBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let status = state
        .vault
        .rotate_encrypted_token(&body.provider_id, &body.nonce_b64, &body.ciphertext_b64)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;
    Ok(Json(json!({ "ok": true, "provider": status })))
}

async fn get_user_memory_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let mem = state
        .coordinator
        .db
        .get_compact_user_memory(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    Ok(Json(mem))
}

#[derive(Deserialize)]
struct BulkMemoryPref {
    k: String,
    v: String,
}

#[derive(Deserialize)]
struct SaveMemoryBody {
    key: Option<String>,
    value: Option<String>,
    preferences: Option<Vec<BulkMemoryPref>>,
}

fn sync_memory_file(workspaces_dir: &Path, user_id: &str, mem: &serde_json::Value) -> Option<String> {
    let uid = sanitize_id(user_id, "guest");
    let dir = workspaces_dir.join("memory");
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let path = dir.join(format!("{uid}.json"));
    if let Ok(pretty) = serde_json::to_string_pretty(mem)
        && std::fs::write(&path, pretty).is_ok()
    {
        return Some(path.display().to_string());
    }
    None
}

async fn save_user_memory_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<String>,
    Json(body): Json<SaveMemoryBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    if let (Some(k), Some(v)) = (body.key.as_deref(), body.value.as_deref()) {
        if !v.trim().is_empty() {
            state
                .coordinator
                .db
                .upsert_user_memory(&user_id, k, v)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
        }
    }
    if let Some(prefs) = body.preferences {
        for p in prefs {
            if !p.k.trim().is_empty() && !p.v.trim().is_empty() {
                state
                    .coordinator
                    .db
                    .upsert_user_memory(&user_id, &p.k, &p.v)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
            }
        }
    }
    let mem = state
        .coordinator
        .db
        .get_compact_user_memory(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    let file_path = sync_memory_file(&state.coordinator.config.workspaces_dir, &user_id, &mem);
    Ok(Json(json!({ "ok": true, "memory": mem, "memory_file": file_path })))
}

async fn delete_user_memory_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((user_id, key)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    state
        .coordinator
        .db
        .delete_user_memory(&user_id, &key)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    let mem = state
        .coordinator
        .db
        .get_compact_user_memory(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    let file_path = sync_memory_file(&state.coordinator.config.workspaces_dir, &user_id, &mem);
    Ok(Json(json!({ "ok": true, "memory": mem, "memory_file": file_path })))
}

#[derive(Deserialize)]
struct SelectedSfxInput {
    path: String,
    kind: String,
}

#[derive(Deserialize)]
struct InitJobBody {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    #[serde(rename = "shopName")]
    shop_name: Option<String>,
    phone: Option<String>,
    handle: Option<String>,
    address: Option<String>,
    prompt: Option<String>,
    #[serde(rename = "aspectRatio")]
    aspect_ratio: Option<String>,
    #[serde(rename = "stylePack")]
    style_pack: Option<String>,
    #[serde(rename = "selectedSfx")]
    selected_sfx: Option<Vec<SelectedSfxInput>>,
}

async fn init_job_fast_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<InitJobBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    check_rate_limit(&state, &headers)?;
    check_api_auth(&state, &headers)?;

    let uid = sanitize_id(body.user_id.as_deref().unwrap_or("guest"), "guest");
    let mut brand = state
        .coordinator
        .db
        .get_brand_kit(&uid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    if body.shop_name.is_some() || body.phone.is_some() || body.handle.is_some() || body.address.is_some() {
        if let Some(v) = body.shop_name.filter(|s| !s.trim().is_empty()) { brand.shop_name = v; }
        if let Some(v) = body.phone.filter(|s| !s.trim().is_empty()) { brand.phone = v; }
        if let Some(v) = body.handle.filter(|s| !s.trim().is_empty()) { brand.handle = v; }
        if let Some(v) = body.address.filter(|s| !s.trim().is_empty()) { brand.address = v; }
        brand = state
            .coordinator
            .db
            .upsert_brand_kit(&brand)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    }

    let job = state
        .coordinator
        .db
        .create_job(
            &uid,
            "web_studio",
            None,
            body.prompt.as_deref().unwrap_or(""),
            body.aspect_ratio.as_deref().unwrap_or("9:16"),
            body.style_pack.as_deref().unwrap_or("cinematic-multi-template"),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let jp = ensure_job_workspace(&state.coordinator.config.workspaces_dir, &job.user_id, &job.job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    if let Some(ref saved_logo) = brand.logo_path
        && Path::new(saved_logo).exists()
    {
        let fname = Path::new(saved_logo).file_name().and_then(|s| s.to_str()).unwrap_or("logo.jpg");
        let dest = jp.input_root.join("logo").join(fname);
        if tokio::fs::copy(saved_logo, &dest).await.is_ok() {
            let _ = state.coordinator.db.add_job_asset(&job.job_id, "logo", fname, &dest.display().to_string(), true);
        }
    }

    if let Some(sfx_list) = body.selected_sfx {
        for s in sfx_list {
            let _ = state.coordinator.db.add_job_sfx(&job.job_id, &s.path, &s.kind);
        }
    }

    Ok((StatusCode::CREATED, Json(json!({ "ok": true, "job": job }))))
}

async fn upload_job_asset_fast_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let job = state
        .coordinator
        .db
        .get_job(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "error": "job not found" }))))?;

    let jp = ensure_job_workspace(&state.coordinator.config.workspaces_dir, &job.user_id, &job.job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let mut saved_count = 0usize;
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let field_name = field.name().unwrap_or("references").to_string();
        let Some(fname) = field.file_name().map(ToString::to_string) else {
            continue;
        };
        let slot = normalize_slot(&field_name);
        let safe_name = sanitize_filename(&fname, "upload.bin");
        let dest = jp
            .input_root
            .join(slot)
            .join(format!("{}_{}", chrono::Utc::now().timestamp_millis(), safe_name));
        let file = tokio::fs::File::create(&dest)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
        let mut writer = BufWriter::with_capacity(1024 * 1024, file);
        let mut magic_buf: Vec<u8> = Vec::with_capacity(64);
        while let Ok(Some(chunk)) = field.chunk().await {
            if magic_buf.len() < 64 {
                let take = (64 - magic_buf.len()).min(chunk.len());
                magic_buf.extend_from_slice(&chunk[..take]);
            }
            writer
                .write_all(&chunk)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
        }
        let _ = writer.flush().await;

        if !magic_buf.is_empty()
            && let Err(reason) = validate_media_magic(&magic_buf, &safe_name)
        {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))));
        }

        let _ = state.coordinator.db.add_job_asset(
            &job.job_id,
            slot,
            &safe_name,
            &dest.display().to_string(),
            false,
        );
        if slot == "logo"
            && let Ok(logo_dir) = user_brand_logo_dir(&state.coordinator.config.workspaces_dir, &job.user_id)
        {
            let brand_logo_dest = logo_dir.join(&safe_name);
            if tokio::fs::copy(&dest, &brand_logo_dest).await.is_ok()
                && let Ok(mut b) = state.coordinator.db.get_brand_kit(&job.user_id)
            {
                b.logo_path = Some(brand_logo_dest.display().to_string());
                let _ = state.coordinator.db.upsert_brand_kit(&b);
            }
        }
        saved_count += 1;
    }

    Ok(Json(json!({ "ok": true, "job_id": job_id, "saved_count": saved_count })))
}

async fn start_job_fast_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    if state
        .coordinator
        .db
        .get_job(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?
        .is_none()
    {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "error": "job not found" }))));
    }
    state.coordinator.spawn_process_job(job_id.clone());
    Ok(Json(json!({ "ok": true, "job_id": job_id, "started": true })))
}

async fn network_info_handler(State(state): State<AppState>) -> Json<serde_json::Value> {
    let lan_ip = std::net::UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|s| {
            s.connect("8.8.8.8:80").ok()?;
            s.local_addr().ok().map(|a| a.ip().to_string())
        })
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = state.coordinator.config.port;
    Json(json!({
        "lan_ip": lan_ip,
        "port": port,
        "lan_url": format!("http://{lan_ip}:{port}"),
        "public_url": state.coordinator.config.public_base_url,
        "wa_qr_enabled": state.coordinator.config.wa_qr_enabled,
        "wa_cloud_enabled": state.coordinator.config.wa_cloud_enabled
    }))
}

async fn sfx_upload_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let mut kind = "sfx".to_string();
    let mut category = "general".to_string();
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut orig_name = String::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if field.file_name().is_some() {
            orig_name = sanitize_filename(field.file_name().unwrap_or("custom.mp3"), "custom.mp3");
            let data = field
                .bytes()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;
            file_bytes = Some(data.to_vec());
        } else if let Ok(txt) = field.text().await {
            if name == "kind" { kind = if txt.trim() == "music" { "music".into() } else { "sfx".into() }; }
            if name == "category" { category = sanitize_id(&txt, "general"); }
        }
    }

    let Some(bytes) = file_bytes else {
        return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "audio file required" }))));
    };
    match validate_media_magic(&bytes, &orig_name) {
        Ok(crate::security::DetectedMediaKind::Audio) => {}
        Ok(_) => return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "only audio files (.mp3, .wav, .ogg, .m4a) allowed in SFX library" })))),
        Err(reason) => return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": reason })))),
    }

    let target_dir = if kind == "music" {
        state.coordinator.config.sfx_dir.join("music")
    } else if category == "general" {
        state.coordinator.config.sfx_dir.join("sfx")
    } else {
        state.coordinator.config.sfx_dir.join("sfx").join(&category)
    };
    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let dest = target_dir.join(&orig_name);
    tokio::fs::write(&dest, &bytes)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    Ok(Json(json!({
        "ok": true,
        "name": orig_name,
        "kind": kind,
        "category": category,
        "path": dest
    })))
}

// ── R2 Cloud Storage ──────────────────────────────────────────

async fn cloud_status_handler(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    Json(json!({
        "connected": state.r2.is_some(),
        "bucket": std::env::var("PD_FX_R2_BUCKET").unwrap_or_else(|_| "pd-fx-media".into()),
    }))
}

async fn cloud_list_handler(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let r2 = state.r2.as_ref().ok_or_else(|| {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "R2 not configured" })))
    })?;
    let prefix = params.get("prefix").map(|s| s.as_str()).unwrap_or("");
    let objects = r2.list_objects(prefix).await.map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() })))
    })?;
    let items: Vec<_> = objects.iter().map(|o| json!({ "key": o.key, "size": o.size })).collect();
    Ok(Json(json!({ "objects": items, "count": items.len() })))
}

async fn cloud_upload_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let r2 = state.r2.as_ref().ok_or_else(|| {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "R2 not configured" })))
    })?;

    let mut uploaded = Vec::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.file_name().unwrap_or("file").to_string();
        let key = format!("media/{}", sanitize_filename(&name, "file"));
        let content_type = field.content_type().unwrap_or("application/octet-stream").to_string();
        let data = field.bytes().await.map_err(|e| {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() })))
        })?;
        let url = r2.upload_bytes(&key, &data, &content_type).await.map_err(|e| {
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() })))
        })?;
        uploaded.push(json!({ "key": key, "url": url, "size": data.len() }));
    }
    Ok(Json(json!({ "uploaded": uploaded })))
}

#[derive(Deserialize)]
struct CloudKeyRequest {
    key: String,
}

async fn cloud_download_handler(
    State(state): State<AppState>,
    Json(payload): Json<CloudKeyRequest>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let r2 = state.r2.as_ref().ok_or_else(|| {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "R2 not configured" })))
    })?;
    let data = r2.download(&payload.key).await.map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() })))
    })?;
    let filename = payload.key.rsplit('/').next().unwrap_or("file");
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}\""))
        .body(Body::from(data))
        .unwrap())
}

async fn cloud_delete_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<CloudKeyRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    check_api_auth(&state, &headers)?;
    let r2 = state.r2.as_ref().ok_or_else(|| {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "R2 not configured" })))
    })?;
    r2.delete_object(&payload.key).await.map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() })))
    })?;
    Ok(Json(json!({ "deleted": payload.key })))
}

// ═══ Antigravity Connection Wizard ═══

async fn antigravity_status_handler(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    let cfg = &state.coordinator.config;
    let has_address = cfg.antigravity_ls_address.is_some();
    let has_token = cfg.antigravity_csrf_token.is_some();
    let saved = state.vault.get_antigravity_config();
    let (addr, connected) = if let Some(ref sc) = saved {
        (sc.address.clone(), true)
    } else if has_address {
        (cfg.antigravity_ls_address.clone().unwrap_or_default(), has_token)
    } else {
        (String::new(), false)
    };
    Json(json!({
        "connected": connected,
        "address": addr,
        "model": cfg.antigravity_model,
        "auto_trigger": cfg.antigravity_auto_trigger,
        "source": if saved.is_some() { "vault" } else if has_address { "env" } else { "none" }
    }))
}

async fn antigravity_detect_handler(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    let ports = [3001, 3000, 3002, 8080, 8888, 1420];
    let mut found = Vec::new();
    for port in ports {
        let addr = format!("http://localhost:{port}");
        let check = state.coordinator.http
            .get(&addr)
            .timeout(std::time::Duration::from_millis(800))
            .send()
            .await;
        if let Ok(resp) = check {
            let status = resp.status().as_u16();
            if status < 500 {
                found.push(json!({ "address": addr, "port": port, "status": status }));
            }
        }
    }
    Json(json!({ "found": found, "count": found.len() }))
}

#[derive(Deserialize)]
struct AntigravityTestInput {
    address: String,
    csrf_token: String,
    model: Option<String>,
}

async fn antigravity_test_handler(
    State(state): State<AppState>,
    Json(input): Json<AntigravityTestInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let addr = input.address.trim().trim_end_matches('/');
    if addr.is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "address is required" }))));
    }
    let model = input.model.as_deref().unwrap_or("pro");
    let test_msg = json!({
        "userMessage": {"parts":[{"text":"ping"}]},
        "generationConfig": {"candidateCount": 1, "temperature": 0.1, "maxOutputTokens": 32},
        "model": format!("models/gemini-2.5-{model}")
    });
    let url = format!("{addr}/product.v1.ConversationService/CreateConversation");
    let resp = state.coordinator.http
        .post(&url)
        .header("content-type", "application/json")
        .header("cookie", format!("__Secure-1PSIDCC={}", input.csrf_token.trim()))
        .header("x-goog-ext-353267353-jspb", "")
        .json(&test_msg)
        .send()
        .await;
    match resp {
        Ok(r) => {
            let status = r.status().as_u16();
            if status < 300 {
                Ok(Json(json!({ "ok": true, "status": status, "message": "Connected to Antigravity!" })))
            } else {
                let body = r.text().await.unwrap_or_default();
                Ok(Json(json!({ "ok": false, "status": status, "message": format!("HTTP {status}"), "detail": body.chars().take(200).collect::<String>() })))
            }
        }
        Err(e) => Ok(Json(json!({ "ok": false, "status": 0, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct AntigravitySaveInput {
    address: String,
    csrf_token: String,
    model: Option<String>,
}

async fn antigravity_save_handler(
    State(state): State<AppState>,
    Json(input): Json<AntigravitySaveInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let addr = input.address.trim().trim_end_matches('/').to_string();
    if addr.is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(json!({ "error": "address is required" }))));
    }
    let model = input.model.unwrap_or_else(|| "pro".into());
    state.vault.save_antigravity_config(&addr, &input.csrf_token, &model)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    Ok(Json(json!({ "ok": true, "address": addr, "model": model })))
}

// ═══ HyperFrames Templates ═══

async fn templates_list_handler(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    let tpl_dir = state.coordinator.config.workspaces_dir
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("templates");
    let mut templates = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&tpl_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("html") {
                let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let preview = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|c| c.lines().find(|l| l.contains("<title>")).map(|l| {
                        l.trim()
                            .replace("<title>", "")
                            .replace("</title>", "")
                            .trim()
                            .to_string()
                    }));
                templates.push(json!({
                    "name": name,
                    "title": preview.unwrap_or_else(|| name.replace('-', " ")),
                    "size": size,
                    "url": format!("/api/templates/{}", name)
                }));
            }
        }
    }
    templates.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Json(json!({ "count": templates.len(), "templates": templates, "dir": tpl_dir.display().to_string() }))
}

async fn templates_serve_handler(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Html<String>, (StatusCode, Json<serde_json::Value>)> {
    let clean = sanitize_filename(&name, "template");
    let tpl_dir = state.coordinator.config.workspaces_dir
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("templates");
    let path = tpl_dir.join(format!("{clean}.html"));
    if !path.exists() || !path.starts_with(&tpl_dir) {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "error": "template not found" }))));
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
    Ok(Html(content))
}
