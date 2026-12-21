#![allow(dead_code)]

use std::path::Path;
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use hmac::{Hmac, Mac};
use reqwest::Client;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone, Debug)]
pub struct R2Config {
    pub account_id: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub bucket: String,
}

impl R2Config {
    pub fn from_env() -> Option<Self> {
        let account_id = std::env::var("PD_FX_R2_ACCOUNT_ID").ok().filter(|s| !s.is_empty())?;
        let access_key_id = std::env::var("PD_FX_R2_ACCESS_KEY_ID").ok().filter(|s| !s.is_empty())?;
        let secret_access_key = std::env::var("PD_FX_R2_SECRET_ACCESS_KEY").ok().filter(|s| !s.is_empty())?;
        let bucket = std::env::var("PD_FX_R2_BUCKET").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "pd-fx-media".to_string());
        Some(Self { account_id, access_key_id, secret_access_key, bucket })
    }

    fn endpoint(&self) -> String {
        format!("https://{}.r2.cloudflarestorage.com", self.account_id)
    }
}

#[derive(Clone)]
pub struct R2Client {
    config: R2Config,
    http: Client,
}

impl R2Client {
    pub fn new(config: R2Config) -> Self {
        Self { config, http: Client::new() }
    }

    pub async fn upload_file(&self, key: &str, file_path: &Path) -> Result<String> {
        let body = tokio::fs::read(file_path).await.context("reading file")?;
        self.put_object(key, &body, guess_content_type(file_path)).await
    }

    pub async fn upload_bytes(&self, key: &str, data: &[u8], content_type: &str) -> Result<String> {
        self.put_object(key, data, content_type).await
    }

    pub async fn download(&self, key: &str) -> Result<Vec<u8>> {
        let url = format!("{}/{}/{}", self.config.endpoint(), self.config.bucket, key);
        let now = now_utc();
        let headers = self.sign_request("GET", key, &[], &now)?;

        let resp = self.http.get(&url)
            .header("x-amz-date", &headers.amz_date)
            .header("x-amz-content-sha256", &headers.content_sha256)
            .header("authorization", &headers.authorization)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("R2 GET {key} failed: {status} — {text}");
        }
        Ok(resp.bytes().await?.to_vec())
    }

    pub async fn list_objects(&self, prefix: &str) -> Result<Vec<R2Object>> {
        let url = format!("{}/{}?list-type=2&prefix={}", self.config.endpoint(), self.config.bucket, prefix);
        let now = now_utc();
        let list_key = format!("?list-type=2&prefix={prefix}");
        let headers = self.sign_request("GET", &list_key, &[], &now)?;

        let resp = self.http.get(&url)
            .header("x-amz-date", &headers.amz_date)
            .header("x-amz-content-sha256", &headers.content_sha256)
            .header("authorization", &headers.authorization)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("R2 LIST failed: {status} — {text}");
        }

        let xml = resp.text().await?;
        Ok(parse_list_xml(&xml))
    }

    pub async fn delete_object(&self, key: &str) -> Result<()> {
        let url = format!("{}/{}/{}", self.config.endpoint(), self.config.bucket, key);
        let now = now_utc();
        let headers = self.sign_request("DELETE", key, &[], &now)?;

        let resp = self.http.delete(&url)
            .header("x-amz-date", &headers.amz_date)
            .header("x-amz-content-sha256", &headers.content_sha256)
            .header("authorization", &headers.authorization)
            .send()
            .await?;

        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("R2 DELETE {key} failed: {status} — {text}");
        }
        Ok(())
    }

    pub async fn get_public_url(&self, key: &str) -> String {
        format!("{}/{}/{}", self.config.endpoint(), self.config.bucket, key)
    }

    async fn put_object(&self, key: &str, body: &[u8], content_type: &str) -> Result<String> {
        let url = format!("{}/{}/{}", self.config.endpoint(), self.config.bucket, key);
        let now = now_utc();
        let headers = self.sign_request("PUT", key, body, &now)?;

        let resp = self.http.put(&url)
            .header("content-type", content_type)
            .header("x-amz-date", &headers.amz_date)
            .header("x-amz-content-sha256", &headers.content_sha256)
            .header("authorization", &headers.authorization)
            .body(body.to_vec())
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("R2 PUT {key} failed: {status} — {text}");
        }
        Ok(url)
    }

    fn sign_request(&self, method: &str, key: &str, body: &[u8], now: &UtcTime) -> Result<SignedHeaders> {
        let content_sha256 = hex::encode(Sha256::digest(body));
        let host = format!("{}.r2.cloudflarestorage.com", self.config.account_id);
        let amz_date = now.amz_date();
        let date_stamp = now.date_stamp();
        let region = "auto";
        let service = "s3";

        let canonical_uri = format!("/{}/{}", self.config.bucket, key.split('?').next().unwrap_or(key));
        let canonical_querystring = if key.contains('?') {
            key.split_once('?').map(|(_, q)| q).unwrap_or("")
        } else {
            ""
        };

        let canonical_headers = format!(
            "host:{host}\nx-amz-content-sha256:{content_sha256}\nx-amz-date:{amz_date}\n"
        );
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_querystring}\n{canonical_headers}\n{signed_headers}\n{content_sha256}"
        );

        let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
            hex::encode(Sha256::digest(canonical_request.as_bytes()))
        );

        let signing_key = get_signature_key(
            &self.config.secret_access_key,
            &date_stamp,
            region,
            service,
        );

        let mut mac = HmacSha256::new_from_slice(&signing_key).unwrap();
        mac.update(string_to_sign.as_bytes());
        let signature = hex::encode(mac.finalize().into_bytes());

        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.config.access_key_id
        );

        Ok(SignedHeaders { amz_date, content_sha256, authorization })
    }
}

#[derive(Debug, Clone)]
pub struct R2Object {
    pub key: String,
    pub size: u64,
}

struct SignedHeaders {
    amz_date: String,
    content_sha256: String,
    authorization: String,
}

struct UtcTime {
    year: u32, month: u32, day: u32,
    hour: u32, min: u32, sec: u32,
}

impl UtcTime {
    fn amz_date(&self) -> String {
        format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            self.year, self.month, self.day, self.hour, self.min, self.sec)
    }
    fn date_stamp(&self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }
}

fn now_utc() -> UtcTime {
    let d = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let secs = d.as_secs();
    let days = secs / 86400;
    let time_of_day = secs % 86400;

    let (year, month, day) = civil_from_days(days as i64);
    UtcTime {
        year: year as u32, month: month as u32, day: day as u32,
        hour: (time_of_day / 3600) as u32,
        min: ((time_of_day % 3600) / 60) as u32,
        sec: (time_of_day % 60) as u32,
    }
}

fn civil_from_days(mut z: i64) -> (i64, i64, i64) {
    z += 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as i64, d as i64)
}

fn get_signature_key(secret: &str, date_stamp: &str, region: &str, service: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).unwrap();
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn parse_list_xml(xml: &str) -> Vec<R2Object> {
    let mut objects = Vec::new();
    for content in xml.split("<Contents>").skip(1) {
        let key = content
            .split("<Key>").nth(1)
            .and_then(|s| s.split("</Key>").next())
            .unwrap_or("")
            .to_string();
        let size: u64 = content
            .split("<Size>").nth(1)
            .and_then(|s| s.split("</Size>").next())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if !key.is_empty() {
            objects.push(R2Object { key, size });
        }
    }
    objects
}

fn guess_content_type(path: &Path) -> &str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "glb" => "model/gltf-binary",
        "gltf" => "model/gltf+json",
        "json" => "application/json",
        "html" => "text/html",
        _ => "application/octet-stream",
    }
}
