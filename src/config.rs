use std::path::{Path, PathBuf};

/// Runtime configuration loaded from environment variables / `.env`.
#[derive(Clone, Debug)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub public_base_url: String,
    pub workspaces_dir: PathBuf,
    pub db_path: PathBuf,
    pub sfx_dir: PathBuf,
    pub api_token: Option<String>,
    pub internal_secret: String,
    pub max_upload_bytes: usize,
    pub rate_limit_per_min: u32,
    pub auto_ingest_ffmpeg: bool,
    pub max_concurrent_renders: usize,
    pub antigravity_auto_trigger: bool,
    pub antigravity_ls_address: Option<String>,
    pub antigravity_csrf_token: Option<String>,
    pub antigravity_model: String,
    pub wa_qr_enabled: bool,
    pub wa_qr_bridge_url: String,
    pub wa_cloud_enabled: bool,
    pub wa_cloud_phone_number_id: Option<String>,
    pub wa_cloud_access_token: Option<String>,
    pub wa_cloud_verify_token: String,
    pub wa_cloud_app_secret: Option<String>,
    pub r2_account_id: Option<String>,
    pub r2_access_key_id: Option<String>,
    pub r2_secret_access_key: Option<String>,
    pub r2_bucket: String,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let _ = dotenvy::dotenv();

        let host = env_str("PD_FX_HOST", "0.0.0.0");
        let port = env_u16("PD_FX_PORT", 3080);
        let public_base_url = env_str("PD_FX_PUBLIC_BASE_URL", &format!("http://localhost:{port}"))
            .trim_end_matches('/')
            .to_string();

        let workspaces_dir = PathBuf::from(env_str("PD_FX_WORKSPACES_DIR", "./workspaces"));
        let db_path = env_opt("PD_FX_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspaces_dir.join("pd-fx.db"));

        let default_sfx = Path::new(r"C:\Users\rohit\.gemini\antigravity\scratch\phone-doctor-reel\sound sfx");
        let sfx_dir = env_opt("PD_FX_SFX_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if default_sfx.exists() {
                    default_sfx.to_path_buf()
                } else {
                    PathBuf::from("./sound-sfx")
                }
            });

        let max_upload_mb: usize = env_str("PD_FX_MAX_UPLOAD_MB", "512").parse().unwrap_or(512);

        Self {
            host,
            port,
            public_base_url,
            workspaces_dir,
            db_path,
            sfx_dir,
            api_token: env_opt("PD_FX_API_TOKEN"),
            internal_secret: env_str("PD_FX_INTERNAL_SECRET", "change-me-local-bridge-secret"),
            max_upload_bytes: max_upload_mb.saturating_mul(1024 * 1024),
            rate_limit_per_min: env_str("PD_FX_RATE_LIMIT_PER_MIN", "120").parse().unwrap_or(120),
            auto_ingest_ffmpeg: env_bool("PD_FX_AUTO_INGEST_FFMPEG", true),
            max_concurrent_renders: env_str("PD_FX_MAX_CONCURRENT_RENDERS", "1")
                .parse::<usize>()
                .unwrap_or(1)
                .max(1),
            antigravity_auto_trigger: env_bool("PD_FX_ANTIGRAVITY_AUTO_TRIGGER", true),
            antigravity_ls_address: env_opt("PD_FX_ANTIGRAVITY_LS_ADDRESS")
                .or_else(|| env_opt("ANTIGRAVITY_LS_ADDRESS")),
            antigravity_csrf_token: env_opt("PD_FX_ANTIGRAVITY_CSRF_TOKEN")
                .or_else(|| env_opt("ANTIGRAVITY_CSRF_TOKEN")),
            antigravity_model: env_str("PD_FX_ANTIGRAVITY_MODEL", "pro"),
            wa_qr_enabled: env_bool("PD_FX_WA_QR_ENABLED", true),
            wa_qr_bridge_url: env_str("PD_FX_WA_QR_BRIDGE_URL", "http://127.0.0.1:3081")
                .trim_end_matches('/')
                .to_string(),
            wa_cloud_enabled: env_bool("PD_FX_WA_CLOUD_ENABLED", false),
            wa_cloud_phone_number_id: env_opt("PD_FX_WA_CLOUD_PHONE_NUMBER_ID"),
            wa_cloud_access_token: env_opt("PD_FX_WA_CLOUD_ACCESS_TOKEN"),
            wa_cloud_verify_token: env_str("PD_FX_WA_CLOUD_VERIFY_TOKEN", "pd-fx-verify"),
            wa_cloud_app_secret: env_opt("PD_FX_WA_CLOUD_APP_SECRET"),
            r2_account_id: env_opt("PD_FX_R2_ACCOUNT_ID"),
            r2_access_key_id: env_opt("PD_FX_R2_ACCESS_KEY_ID"),
            r2_secret_access_key: env_opt("PD_FX_R2_SECRET_ACCESS_KEY"),
            r2_bucket: env_str("PD_FX_R2_BUCKET", "pd-fx-media"),
        }
    }
}

fn env_str(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn env_u16(key: &str, default: u16) -> u16 {
    std::env::var(key).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(default)
}

fn env_bool(key: &str, default: bool) -> bool {
    std::env::var(key)
        .ok()
        .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(default)
}
