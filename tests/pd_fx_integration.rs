use std::fs;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use pd_fx::config::AppConfig;
use pd_fx::db::Database;
use pd_fx::mcp::handle_mcp_request;
use pd_fx::queue::JobCoordinator;
use pd_fx::security::{
    sanitize_id, sign_internal_payload, validate_media_magic, verify_meta_signature, DetectedMediaKind,
    RateLimiter,
};
use pd_fx::vault::EncryptedVault;
use pd_fx::web::build_router;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

fn test_config(tmp: &TempDir) -> AppConfig {
    let ws = tmp.path().join("workspaces");
    let sfx = tmp.path().join("sfx-lib");
    fs::create_dir_all(sfx.join("sfx")).unwrap();
    fs::create_dir_all(sfx.join("music")).unwrap();
    fs::write(sfx.join("sfx").join("whoosh_01.mp3"), b"ID3fake").unwrap();
    fs::write(sfx.join("music").join("ncs_track.mp3"), b"ID3music").unwrap();

    AppConfig {
        host: "127.0.0.1".into(),
        port: 0,
        public_base_url: "http://127.0.0.1:3080".into(),
        workspaces_dir: ws.clone(),
        db_path: ws.join("pd-fx.db"),
        sfx_dir: sfx,
        api_token: None,
        internal_secret: "test-internal-secret".into(),
        max_upload_bytes: 50 * 1024 * 1024,
        rate_limit_per_min: 100,
        auto_ingest_ffmpeg: false,
        max_concurrent_renders: 1,
        antigravity_auto_trigger: false,
        antigravity_ls_address: None,
        antigravity_csrf_token: None,
        antigravity_model: "pro".into(),
        wa_qr_enabled: true,
        wa_qr_bridge_url: "http://127.0.0.1:3999".into(),
        wa_cloud_enabled: true,
        wa_cloud_phone_number_id: None,
        wa_cloud_access_token: None,
        wa_cloud_verify_token: "verify-xyz".into(),
        wa_cloud_app_secret: Some("meta-secret".into()),
    }
}

#[test]
fn security_sanitizes_ids_validates_magic_and_checks_hmac() {
    assert_eq!(sanitize_id("../etc/passwd!!phone_doctor", "guest"), "etc_passwd_phone_doctor");

    // Reject Windows PE executable disguised as clip.mp4
    let mz = b"MZ\x90\x00\x03\x00\x00\x00";
    assert!(validate_media_magic(mz, "evil.mp4").is_err());

    // Accept real MP4 ftyp header & PNG header
    let mp4_hdr = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
    assert_eq!(validate_media_magic(mp4_hdr, "IMG_0016.MOV").unwrap(), DetectedMediaKind::Video);

    let png_hdr = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    assert_eq!(validate_media_magic(png_hdr, "logo.png").unwrap(), DetectedMediaKind::Image);

    let glb_hdr = b"glTF\x02\x00\x00\x00\x00\x01\x00\x00";
    assert_eq!(validate_media_magic(glb_hdr, "iphone.glb").unwrap(), DetectedMediaKind::Model3D);

    // HMAC signature verification for Meta Cloud API
    let body = br#"{"entry":[]}"#;
    let sig_hex = sign_internal_payload("meta-secret", body);
    assert!(verify_meta_signature("meta-secret", &format!("sha256={sig_hex}"), body));
    assert!(!verify_meta_signature("meta-secret", "sha256=deadbeef", body));

    let limiter = RateLimiter::new(2);
    assert!(limiter.allow("1.2.3.4"));
    assert!(limiter.allow("1.2.3.4"));
    assert!(!limiter.allow("1.2.3.4"));
}

#[tokio::test]
async fn end_to_end_qr_cloud_pwa_and_mcp_workflow() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp);
    let db = Database::open(&cfg.db_path).unwrap();
    let coordinator = JobCoordinator::new(cfg.clone(), db.clone());
    let app = build_router(cfg.clone(), coordinator);

    // 1. Health endpoint
    let res = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // 2. WhatsApp Cloud webhook challenge + signature enforcement
    let verify = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/webhooks/whatsapp?hub.mode=subscribe&hub.verify_token=verify-xyz&hub.challenge=CHALLENGE123")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(verify.status(), StatusCode::OK);
    let ch = verify.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(ch.as_ref(), b"CHALLENGE123");

    let bad_webhook = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/webhooks/whatsapp")
                .header("x-hub-signature-256", "sha256=invalid")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_webhook.status(), StatusCode::UNAUTHORIZED);

    // 3. QR Sidecar internal ingest (reject unsigned, accept signed + valid media file)
    let raw_clip = tmp.path().join("incoming.mp4");
    fs::write(&raw_clip, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00FAKE_CLIP").unwrap();

    let qr_payload = json!({
        "user_id": "wa_917009746451",
        "reply_to": "917009746451@s.whatsapp.net",
        "action": "asset",
        "slot": "main",
        "file_path": raw_clip,
        "original_name": "shop_hook.mp4"
    })
    .to_string();

    let unsigned_qr = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/internal/whatsapp-qr/ingest")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(qr_payload.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unsigned_qr.status(), StatusCode::UNAUTHORIZED);

    let sig = sign_internal_payload(&cfg.internal_secret, qr_payload.as_bytes());
    let signed_qr = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/internal/whatsapp-qr/ingest")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-pd-fx-signature", sig)
                .body(Body::from(qr_payload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(signed_qr.status(), StatusCode::OK);
    let qr_bytes = signed_qr.into_body().collect().await.unwrap().to_bytes();
    let qr_json: Value = serde_json::from_slice(&qr_bytes).unwrap();
    let job_id = qr_json["job_id"].as_str().unwrap().to_string();

    // Trigger `go` via signed QR call
    let go_payload = json!({
        "user_id": "wa_917009746451",
        "reply_to": "917009746451@s.whatsapp.net",
        "action": "go",
        "text": "Fast 9:16 edit with Phone Doctor branding"
    })
    .to_string();
    let go_sig = sign_internal_payload(&cfg.internal_secret, go_payload.as_bytes());
    let go_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/internal/whatsapp-qr/ingest")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-pd-fx-signature", go_sig)
                .body(Body::from(go_payload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(go_res.status(), StatusCode::OK);

    // Wait briefly for spawned async normalization to complete (`auto_ingest_ffmpeg=false`)
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // 4. Native Rust MCP requests against same SQLite DB
    let list_resp = handle_mcp_request(
        &cfg,
        &db,
        json!(1),
        "tools/call",
        &json!({ "name": "list_pending_jobs", "arguments": {} }),
    )
    .await;
    let listed_txt = list_resp.result.unwrap()["content"][0]["text"].as_str().unwrap().to_string();
    let listed: Value = serde_json::from_str(&listed_txt).unwrap();
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["jobs"][0]["job_id"], job_id);

    let sfx_resp = handle_mcp_request(
        &cfg,
        &db,
        json!(2),
        "tools/call",
        &json!({ "name": "search_sfx_library", "arguments": { "query": "whoosh" } }),
    )
    .await;
    let sfx_txt = sfx_resp.result.unwrap()["content"][0]["text"].as_str().unwrap().to_string();
    let sfx_val: Value = serde_json::from_str(&sfx_txt).unwrap();
    assert_eq!(sfx_val["total_in_library"], 2);
    assert_eq!(sfx_val["matched_count"], 1);

    // 4b. Publish live preview frame via MCP & fetch over HTTP + remote command
    let snap_png = tmp.path().join("scene1.png");
    fs::write(&snap_png, b"\x89PNG\r\n\x1a\nFRAME1").unwrap();
    let preview_resp = handle_mcp_request(
        &cfg,
        &db,
        json!(4),
        "tools/call",
        &json!({
            "name": "publish_live_preview",
            "arguments": {
                "jobId": job_id,
                "previewImagePath": snap_png,
                "progressPercent": 55,
                "statusMessage": "Rendering 3D phone scene"
            }
        }),
    )
    .await;
    assert!(preview_resp.error.is_none());

    let prev_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/jobs/{job_id}/previews"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prev_list.status(), StatusCode::OK);
    let prev_json: Value = serde_json::from_slice(&prev_list.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(prev_json["previews"].as_array().unwrap().len(), 1);

    let cmd_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/jobs/{job_id}/command"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"revise","text":"make 3D intro faster"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cmd_res.status(), StatusCode::OK);

    // 5. Deliver final video via MCP & download via HTTP
    let final_mp4 = tmp.path().join("final-reel.mp4");
    fs::write(&final_mp4, b"FINAL_RUST_MP4_STREAM").unwrap();
    let deliver_resp = handle_mcp_request(
        &cfg,
        &db,
        json!(3),
        "tools/call",
        &json!({
            "name": "deliver_video_to_user",
            "arguments": { "jobId": job_id, "outputVideoPath": final_mp4, "summaryNote": "Done!" }
        }),
    )
    .await;
    assert!(deliver_resp.error.is_none());

    let dl = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/jobs/{job_id}/download"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl.status(), StatusCode::OK);
    let body_bytes = dl.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body_bytes.as_ref(), b"FINAL_RUST_MP4_STREAM");
}

#[tokio::test]
async fn encrypted_vault_memory_and_fast_init_work() {
    let tmp = TempDir::new().unwrap();
    let cfg = test_config(&tmp);
    let db = Database::open(&cfg.db_path).unwrap();
    let coordinator = JobCoordinator::new(cfg.clone(), db.clone());
    let app = build_router(cfg.clone(), coordinator);

    // 1. Encrypt an API key with transport key (matching mobile ChaCha20-Poly1305) & rotate via HTTP
    let (nonce_b64, ct_b64) =
        EncryptedVault::encrypt_with_transport_key(&cfg.internal_secret, "AIzaSySecretKey9876");
    let rotate = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings/vault/rotate")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "provider_id": "gemini",
                        "nonce_b64": nonce_b64,
                        "ciphertext_b64": ct_b64
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rotate.status(), StatusCode::OK);

    // Confirm masked preview returned and plaintext never leaked
    let vault_get = app
        .clone()
        .oneshot(Request::builder().uri("/api/settings/vault").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let v_str = String::from_utf8(vault_get.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(v_str.contains("AIza••••9876"));
    assert!(!v_str.contains("AIzaSySecretKey9876"));

    // 2. User memory MCP save + fast job init with pinned SFX
    let save_mem = handle_mcp_request(
        &cfg,
        &db,
        json!(10),
        "tools/call",
        &json!({
            "name": "save_user_memory",
            "arguments": { "userId": "phone_doctor", "key": "pacing", "value": "Fast 1.5s hook + 3D zoom" }
        }),
    )
    .await;
    assert!(save_mem.error.is_none());

    let init_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/jobs/init")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "userId": "phone_doctor",
                        "prompt": "Make energetic shop reel",
                        "selectedSfx": [{ "path": "sfx/whoosh_01.mp3", "kind": "sfx" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(init_res.status(), StatusCode::CREATED);
    let init_json: Value = serde_json::from_slice(&init_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let fast_job_id = init_json["job"]["job_id"].as_str().unwrap();

    // 3. Test custom SFX upload + network-info + resume after Google account switch
    let net_res = app
        .clone()
        .oneshot(Request::builder().uri("/api/network-info").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(net_res.status(), StatusCode::OK);

    let boundary = "----PDFXBOUNDARY";
    let mut mp_body = Vec::new();
    mp_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nsfx\r\n").as_bytes());
    mp_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"category\"\r\n\r\nwhoosh\r\n").as_bytes());
    mp_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"custom_hit.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\n").as_bytes());
    mp_body.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x00CUSTOM_SFX_DATA");
    mp_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let sfx_up = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sfx/upload")
                .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
                .body(Body::from(mp_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sfx_up.status(), StatusCode::OK);
    assert!(cfg.sfx_dir.join("sfx").join("whoosh").join("custom_hit.mp3").exists());

    let resume_res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/jobs/{fast_job_id}/command"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"resume"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resume_res.status(), StatusCode::OK);

    let det = handle_mcp_request(
        &cfg,
        &db,
        json!(11),
        "tools/call",
        &json!({ "name": "get_job_details", "arguments": { "jobId": fast_job_id } }),
    )
    .await;
    let det_txt = det.result.unwrap()["content"][0]["text"].as_str().unwrap().to_string();
    let det_json: Value = serde_json::from_str(&det_txt).unwrap();
    assert_eq!(det_json["selected_sfx"].as_array().unwrap().len(), 1);
    assert_eq!(det_json["user_memory"]["preferences"][0]["v"], "Fast 1.5s hook + 3D zoom");
    assert!(det_json["recommended_render"]["workers"].as_u64().unwrap() >= 2);
}
