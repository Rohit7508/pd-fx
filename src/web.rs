use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tower_http::cors::CorsLayer;

use crate::config::AppConfig;
use crate::db::BrandKit;
use crate::queue::JobCoordinator;
use crate::security::{
    constant_time_eq, sanitize_filename, sanitize_id, validate_media_magic, verify_meta_signature,
    RateLimiter,
};
use crate::sfx::search_sfx_library;
use crate::whatsapp_cloud::handle_cloud_webhook;
use crate::workspaces::{ensure_job_workspace, normalize_slot, user_brand_logo_dir};

const PWA_HTML: &str = include_str!("pwa.html");

#[derive(Clone)]
pub struct AppState {
    pub coordinator: JobCoordinator,
    pub rate_limiter: Arc<RateLimiter>,
}

pub fn build_router(config: AppConfig, coordinator: JobCoordinator) -> Router {
    let limit_bytes = config.max_upload_bytes.max(10 * 1024 * 1024);
    let state = AppState {
        coordinator,
        rate_limiter: Arc::new(RateLimiter::new(config.rate_limit_per_min)),
    };

    Router::new()
        .route("/", get(serve_pwa))
        .route("/manifest.webmanifest", get(serve_manifest))
        .route("/health", get(health_handler))
        .route("/api/sfx", get(sfx_handler))
        .route("/api/users/{user_id}/brand-kit", get(get_brand_kit_handler).post(save_brand_kit_handler))
        .route("/api/jobs", get(list_jobs_handler).post(create_job_handler))
        .route("/api/jobs/{job_id}", get(get_job_handler))
        .route("/api/jobs/{job_id}/download", get(download_job_handler))
        .route("/api/internal/whatsapp-qr/ingest", post(qr_bridge_ingest_handler))
        .route("/api/internal/delivered/{job_id}", post(internal_delivered_handler))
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
            let mut file = tokio::fs::File::create(&temp_path)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

            let mut magic_buf: Vec<u8> = Vec::with_capacity(64);
            while let Ok(Some(chunk)) = field.chunk().await {
                if magic_buf.len() < 64 {
                    let take = (64 - magic_buf.len()).min(chunk.len());
                    magic_buf.extend_from_slice(&chunk[..take]);
                }
                file.write_all(&chunk)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;
            }
            let _ = file.flush().await;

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
        state.coordinator.notify_delivery(&job).await;
    }
    Ok(Json(json!({ "ok": true, "job_id": job_id })))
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
