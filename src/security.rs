use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Sanitize a userId or jobId to safe `[a-zA-Z0-9_-]` characters, blocking all traversal.
pub fn sanitize_id(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    let mut last_underscore = false;
    for ch in raw.trim().chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            if ch == '_' {
                if !last_underscore && !out.is_empty() {
                    out.push('_');
                }
                last_underscore = true;
            } else {
                out.push(ch);
                last_underscore = false;
            }
        } else if !last_underscore && !out.is_empty() {
            out.push('_');
            last_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sanitize an uploaded filename to a single safe filename component.
pub fn sanitize_filename(raw: &str, fallback: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(fallback);
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    cleaned = cleaned.trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned.chars().take(120).collect()
    }
}

/// Verify that `candidate` stays strictly inside `root` without escaping via `..`.
pub fn safe_join(root: &Path, relative_parts: &[&str]) -> anyhow::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in relative_parts {
        let rel = Path::new(part);
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => path.push(seg),
                _ => anyhow::bail!("unsafe path component in {:?}", part),
            }
        }
    }
    Ok(path)
}

/// Constant-time byte comparison for API bearer tokens and webhook secrets.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    ab.ct_eq(bb).into()
}

/// Verify Meta WhatsApp Cloud API `X-Hub-Signature-256: sha256=<hex>` header.
pub fn verify_meta_signature(app_secret: &str, header_value: &str, body: &[u8]) -> bool {
    let Some(hex_sig) = header_value.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_sig.trim()) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(app_secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

/// Sign internal bridge calls between WhatsApp QR sidecar and Rust intake server.
pub fn sign_internal_payload(secret: &str, payload: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(payload);
    hex::encode(mac.finalize().into_bytes())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedMediaKind {
    Video,
    Image,
    Audio,
    Model3D,
}

/// Inspect file header magic bytes to reject spoofed executables or invalid uploads.
pub fn validate_media_magic(header: &[u8], filename: &str) -> Result<DetectedMediaKind, String> {
    if header.len() < 4 {
        return Err("file too small to verify signature".into());
    }
    // Reject obvious executables/scripts immediately
    if header.starts_with(b"MZ") || header.starts_with(b"\x7fELF") || header.starts_with(b"#!") {
        return Err("executable payload blocked".into());
    }
    let lower = filename.to_ascii_lowercase();

    // MP4 / MOV / M4V / M4A / HEIC / HEIF (ISO Base Media File Format: `ftyp` at offset 4)
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        let brand = &header[8..12];
        if brand == b"heic" || brand == b"heix" || brand == b"hevc" || brand == b"mif1" || brand == b"msf1" {
            return Ok(DetectedMediaKind::Image);
        }
        if brand == b"M4A " || lower.ends_with(".m4a") {
            return Ok(DetectedMediaKind::Audio);
        }
        return Ok(DetectedMediaKind::Video);
    }

    // JPEG: FF D8 FF
    if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(DetectedMediaKind::Image);
    }
    // PNG: 89 50 4E 47 0D 0A 1A 0A
    if header.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Ok(DetectedMediaKind::Image);
    }
    // RIFF (WEBP / WAV / AVI)
    if header.len() >= 12 && &header[0..4] == b"RIFF" {
        let kind = &header[8..12];
        if kind == b"WEBP" {
            return Ok(DetectedMediaKind::Image);
        }
        if kind == b"WAVE" {
            return Ok(DetectedMediaKind::Audio);
        }
        if kind == b"AVI " {
            return Ok(DetectedMediaKind::Video);
        }
    }
    // MKV / WebM EBML header: 1A 45 DF A3
    if header.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Ok(DetectedMediaKind::Video);
    }
    // OGG: OggS
    if header.starts_with(b"OggS") {
        return Ok(DetectedMediaKind::Audio);
    }
    // MP3: ID3 or MPEG sync frame (0xFF 0xE0 mask)
    if header.starts_with(b"ID3") || (header[0] == 0xFF && (header[1] & 0xE0) == 0xE0) {
        return Ok(DetectedMediaKind::Audio);
    }
    // AAC ADTS: FF F1 or FF F9
    if header[0] == 0xFF && (header[1] == 0xF1 || header[1] == 0xF9) {
        return Ok(DetectedMediaKind::Audio);
    }
    // 3D GLB binary (`glTF`) or JSON `.gltf`
    if header.starts_with(b"glTF") {
        return Ok(DetectedMediaKind::Model3D);
    }
    if lower.ends_with(".gltf") && header.first() == Some(&b'{') {
        let preview = String::from_utf8_lossy(header);
        if preview.contains("\"asset\"") {
            return Ok(DetectedMediaKind::Model3D);
        }
    }

    Err(format!("unrecognized or disallowed media signature for `{filename}`"))
}

/// Lightweight per-IP sliding window rate limiter.
pub struct RateLimiter {
    max_requests: u32,
    window: Duration,
    buckets: Mutex<HashMap<String, Vec<Instant>>>,
}

impl RateLimiter {
    pub fn new(max_requests_per_min: u32) -> Self {
        Self {
            max_requests: max_requests_per_min.max(1),
            window: Duration::from_secs(60),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let list = map.entry(key.to_string()).or_default();
        list.retain(|&t| now.duration_since(t) < self.window);
        if list.len() >= self.max_requests as usize {
            return false;
        }
        list.push(now);
        true
    }
}
