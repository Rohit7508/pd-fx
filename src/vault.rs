use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatus {
    pub id: String,
    pub group: String,
    pub label: String,
    pub env_var: String,
    pub free_tier_note: String,
    pub signup_url: String,
    pub configured: bool,
    pub masked_preview: String,
    pub live_status: String,
    pub balance_or_quota: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredVaultFile {
    version: u8,
    nonce_b64: String,
    ciphertext_b64: String,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PlainVaultMap {
    secrets: HashMap<String, String>,
    updated_at: HashMap<String, String>,
    #[serde(default)]
    last_status: HashMap<String, (String, String)>,
    #[serde(default)]
    antigravity: Option<AntigravityConfigStored>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AntigravityConfigStored {
    pub address: String,
    pub csrf_token: String,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct AntigravityConfig {
    pub address: String,
    pub csrf_token: String,
    pub model: String,
}

pub struct ProviderMeta {
    pub id: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub env_var: &'static str,
    pub free_tier_note: &'static str,
    pub signup_url: &'static str,
}

pub const SUPPORTED_PROVIDERS: [ProviderMeta; 11] = [
    ProviderMeta {
        id: "gemini",
        group: "google_unified",
        label: "Google AI Studio #1 (Gemini + Imagen + Veo + Audio)",
        env_var: "GEMINI_API_KEY",
        free_tier_note: "1 Google login unlocks LLM, Imagen images, Veo video & TTS",
        signup_url: "https://aistudio.google.com/apikey",
    },
    ProviderMeta {
        id: "gemini_backup",
        group: "google_unified",
        label: "Google AI Studio #2 (Backup Google Account)",
        env_var: "GEMINI_API_KEY_BACKUP",
        free_tier_note: "Failover Google account when Account #1 hits daily limits",
        signup_url: "https://aistudio.google.com/apikey",
    },
    ProviderMeta {
        id: "groq",
        group: "free_ai",
        label: "Groq Free AI (Whisper Audio + Fast Llama)",
        env_var: "GROQ_API_KEY",
        free_tier_note: "Free tier daily audio transcription + fast planning",
        signup_url: "https://console.groq.com/keys",
    },
    ProviderMeta {
        id: "huggingface",
        group: "free_ai",
        label: "Hugging Face Inference (FLUX Images + Open 3D)",
        env_var: "HF_TOKEN",
        free_tier_note: "Free monthly inference quota for FLUX & open-source models",
        signup_url: "https://huggingface.co/settings/tokens",
    },
    ProviderMeta {
        id: "pexels",
        group: "free_media",
        label: "Pexels Free Stock (HD Video B-Roll & Photos)",
        env_var: "PEXELS_API_KEY",
        free_tier_note: "Free 200 req/hr & 20,000 req/mo (no card required)",
        signup_url: "https://www.pexels.com/api/",
    },
    ProviderMeta {
        id: "sketchfab",
        group: "free_media",
        label: "Sketchfab Free 3D Models (.GLB / .GLTF)",
        env_var: "SKETCHFAB_API_TOKEN",
        free_tier_note: "Free search & download of CC-licensed 3D models",
        signup_url: "https://sketchfab.com/settings/password",
    },
    ProviderMeta {
        id: "tripo3d",
        group: "3d_credits",
        label: "Tripo 3D (AI Text/Image to 3D)",
        env_var: "TRIPO_API_KEY",
        free_tier_note: "Shows exact live credit balance from Tripo API",
        signup_url: "https://platform.tripo3d.ai/",
    },
    ProviderMeta {
        id: "meshy",
        group: "3d_credits",
        label: "Meshy 3D (Free Tier AI 3D Props)",
        env_var: "MESHY_API_KEY",
        free_tier_note: "Free monthly credits for 3D GLB/FBX generation",
        signup_url: "https://www.meshy.ai/api",
    },
    ProviderMeta {
        id: "hyperframes",
        group: "cloud_deploy",
        label: "HeyGen / HyperFrames Cloud Render",
        env_var: "HEYGEN_API_KEY",
        free_tier_note: "Optional cloud render quota (local laptop render is free)",
        signup_url: "https://app.heygen.com/settings",
    },
    ProviderMeta {
        id: "wa_cloud",
        group: "cloud_deploy",
        label: "Meta WhatsApp Cloud API Token",
        env_var: "PD_FX_WA_CLOUD_ACCESS_TOKEN",
        free_tier_note: "Public SaaS webhook mode (Shop QR mode is free & local)",
        signup_url: "https://developers.facebook.com/",
    },
    ProviderMeta {
        id: "pd_fx_api",
        group: "cloud_deploy",
        label: "PD-FX Public API Access Token",
        env_var: "PD_FX_API_TOKEN",
        free_tier_note: "Protects public HTTPS uploads when exposed online",
        signup_url: "",
    },
];

#[derive(Clone)]
pub struct EncryptedVault {
    vault_path: PathBuf,
    master_key: [u8; 32],
    transport_key: [u8; 32],
    cache: Arc<RwLock<PlainVaultMap>>,
}

impl EncryptedVault {
    /// Load or initialize the ChaCha20-Poly1305 encrypted token vault on disk.
    pub fn open(workspaces_dir: &Path, internal_secret: &str) -> anyhow::Result<Self> {
        fs::create_dir_all(workspaces_dir)?;
        let key_path = workspaces_dir.join(".vault.key");
        let vault_path = workspaces_dir.join("vault.enc.json");

        let master_key: [u8; 32] = if key_path.exists() {
            let raw = fs::read_to_string(&key_path)?;
            let bytes = B64.decode(raw.trim())?;
            bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("corrupted .vault.key length"))?
        } else {
            let mut k = [0u8; 32];
            let seed1 = uuid::Uuid::new_v4().as_bytes().to_vec();
            let seed2 = uuid::Uuid::new_v4().as_bytes().to_vec();
            let mut hasher = Sha256::new();
            hasher.update(&seed1);
            hasher.update(&seed2);
            hasher.update(internal_secret.as_bytes());
            k.copy_from_slice(&hasher.finalize());
            fs::write(&key_path, B64.encode(k))?;
            k
        };

        let mut t_hasher = Sha256::new();
        t_hasher.update(b"pd-fx-mobile-transport-v1:");
        t_hasher.update(internal_secret.as_bytes());
        let transport_key: [u8; 32] = t_hasher.finalize().into();

        let mut map = if vault_path.exists() {
            Self::decrypt_file(&vault_path, &master_key).unwrap_or_default()
        } else {
            PlainVaultMap::default()
        };

        for meta in &SUPPORTED_PROVIDERS {
            if !map.secrets.contains_key(meta.id)
                && let Ok(v) = std::env::var(meta.env_var)
                && !v.trim().is_empty()
            {
                map.secrets.insert(meta.id.to_string(), v.trim().to_string());
                map.updated_at.insert(meta.id.to_string(), "inherited_env".into());
            }
        }

        Ok(Self {
            vault_path,
            master_key,
            transport_key,
            cache: Arc::new(RwLock::new(map)),
        })
    }

    pub fn transport_key_fingerprint(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.transport_key);
        hex::encode(&h.finalize()[..6])
    }

    /// Decrypt an encrypted token payload sent from mobile/desktop (`ChaCha20-Poly1305`) and store encrypted at rest.
    pub fn rotate_encrypted_token(
        &self,
        provider_id: &str,
        nonce_b64: &str,
        ciphertext_b64: &str,
    ) -> anyhow::Result<ProviderStatus> {
        if !SUPPORTED_PROVIDERS.iter().any(|m| m.id == provider_id) {
            anyhow::bail!("unsupported provider id: {provider_id}");
        }
        let nonce_bytes = B64.decode(nonce_b64.trim())?;
        if nonce_bytes.len() != 12 {
            anyhow::bail!("nonce must be 12 bytes");
        }
        let ct_bytes = B64.decode(ciphertext_b64.trim())?;
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.transport_key));
        let plaintext = cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ct_bytes.as_ref())
            .map_err(|_| anyhow::anyhow!("decryption failed: pairing secret mismatch or tampered payload"))?;

        let token = String::from_utf8(plaintext)?.trim().to_string();
        if token.is_empty() {
            anyhow::bail!("decrypted token cannot be empty");
        }

        self.set_plain_secret(provider_id, &token)
    }

    pub fn set_plain_secret(&self, provider_id: &str, token: &str) -> anyhow::Result<ProviderStatus> {
        let now = chrono::Utc::now().to_rfc3339();
        {
            let mut guard = self.cache.write().map_err(|_| anyhow::anyhow!("vault lock poisoned"))?;
            guard.secrets.insert(provider_id.to_string(), token.to_string());
            guard.updated_at.insert(provider_id.to_string(), now);
            guard.last_status.remove(provider_id);
            self.persist_locked(&guard)?;
        }
        Ok(self.single_status(provider_id, "updated (encrypted)", None))
    }

    pub fn get_secret(&self, provider_id: &str) -> Option<String> {
        let guard = self.cache.read().ok()?;
        guard.secrets.get(provider_id).cloned()
    }

    /// Return masked status list including cached last balance/quota (never exposes raw keys).
    pub fn list_masked_statuses(&self) -> Vec<ProviderStatus> {
        let cached = self
            .cache
            .read()
            .ok()
            .map(|g| g.last_status.clone())
            .unwrap_or_default();

        SUPPORTED_PROVIDERS
            .iter()
            .map(|meta| {
                if let Some((st, quota)) = cached.get(meta.id) {
                    self.single_status(meta.id, st, Some(quota.clone()))
                } else {
                    self.single_status(meta.id, "ready", None)
                }
            })
            .collect()
    }

    /// Probe live endpoints concurrently to report actual numeric credits, quotas, and rate-limits.
    pub async fn check_live_balances(&self, http: &reqwest::Client) -> Vec<ProviderStatus> {
        let futures: Vec<_> = SUPPORTED_PROVIDERS
            .iter()
            .map(|meta| {
                let id = meta.id;
                let secret = self.get_secret(id);
                let client = http.clone();
                async move {
                    let Some(secret) = secret else {
                        return (id, "missing_key".to_string(), "Not configured".to_string());
                    };
                    probe_provider(&client, id, &secret).await
                }
            })
            .collect();

        let probed = futures_util::future::join_all(futures).await;
        if let Ok(mut guard) = self.cache.write() {
            for (id, st, quota) in &probed {
                if st != "missing_key" {
                    guard.last_status.insert((*id).to_string(), (st.clone(), quota.clone()));
                }
            }
            let _ = self.persist_locked(&guard);
        }

        probed
            .into_iter()
            .map(|(id, st, quota)| self.single_status(id, &st, Some(quota)))
            .collect()
    }

    /// Helper to encrypt any payload with the transport key (matches JS RFC 8439 ChaCha20-Poly1305).
    pub fn encrypt_with_transport_key(internal_secret: &str, plaintext: &str) -> (String, String) {
        let mut t_hasher = Sha256::new();
        t_hasher.update(b"pd-fx-mobile-transport-v1:");
        t_hasher.update(internal_secret.as_bytes());
        let key: [u8; 32] = t_hasher.finalize().into();

        let nonce_raw: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12].try_into().unwrap();
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce_raw), plaintext.as_bytes())
            .expect("chacha20poly1305 encrypt");
        (B64.encode(nonce_raw), B64.encode(ct))
    }

    fn single_status(&self, provider_id: &str, live_status: &str, balance_or_quota: Option<String>) -> ProviderStatus {
        let meta = SUPPORTED_PROVIDERS
            .iter()
            .find(|m| m.id == provider_id)
            .unwrap_or(&SUPPORTED_PROVIDERS[0]);

        let guard = self.cache.read().ok();
        let raw = guard.as_ref().and_then(|g| g.secrets.get(provider_id)).cloned();
        let updated_at = guard.as_ref().and_then(|g| g.updated_at.get(provider_id)).cloned();

        let configured = raw.as_ref().map(|s| !s.is_empty()).unwrap_or(false);
        let masked_preview = raw.map(|s| mask_secret(&s)).unwrap_or_else(|| "Not set".into());

        ProviderStatus {
            id: provider_id.into(),
            group: meta.group.into(),
            label: meta.label.into(),
            env_var: meta.env_var.into(),
            free_tier_note: meta.free_tier_note.into(),
            signup_url: meta.signup_url.into(),
            configured,
            masked_preview,
            live_status: if configured { live_status.into() } else { "missing_key".into() },
            balance_or_quota,
            updated_at,
        }
    }

    pub fn get_antigravity_config(&self) -> Option<AntigravityConfig> {
        let guard = self.cache.read().ok()?;
        guard.antigravity.as_ref().map(|s| AntigravityConfig {
            address: s.address.clone(),
            csrf_token: s.csrf_token.clone(),
            model: s.model.clone(),
        })
    }

    pub fn save_antigravity_config(&self, address: &str, csrf_token: &str, model: &str) -> anyhow::Result<()> {
        let mut guard = self.cache.write().map_err(|_| anyhow::anyhow!("vault lock poisoned"))?;
        guard.antigravity = Some(AntigravityConfigStored {
            address: address.to_string(),
            csrf_token: csrf_token.to_string(),
            model: model.to_string(),
        });
        self.persist_locked(&guard)
    }

    fn persist_locked(&self, map: &PlainVaultMap) -> anyhow::Result<()> {
        let json_bytes = serde_json::to_vec(map)?;
        let nonce_raw: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12].try_into().unwrap();
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.master_key));
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce_raw), json_bytes.as_ref())
            .map_err(|_| anyhow::anyhow!("vault encryption failed"))?;

        let stored = StoredVaultFile {
            version: 1,
            nonce_b64: B64.encode(nonce_raw),
            ciphertext_b64: B64.encode(ct),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        let tmp_path = self.vault_path.with_extension("tmp");
        fs::write(&tmp_path, serde_json::to_vec_pretty(&stored)?)?;
        fs::rename(&tmp_path, &self.vault_path)?;
        Ok(())
    }

    fn decrypt_file(path: &Path, key: &[u8; 32]) -> anyhow::Result<PlainVaultMap> {
        let stored: StoredVaultFile = serde_json::from_slice(&fs::read(path)?)?;
        let nonce = B64.decode(stored.nonce_b64)?;
        let ct = B64.decode(stored.ciphertext_b64)?;
        let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
        let pt = cipher
            .decrypt(Nonce::from_slice(&nonce), ct.as_ref())
            .map_err(|_| anyhow::anyhow!("vault file decrypt failed"))?;
        Ok(serde_json::from_slice(&pt)?)
    }
}

async fn probe_provider(client: &reqwest::Client, id: &str, secret: &str) -> (&'static str, String, String) {
    let id_static = SUPPORTED_PROVIDERS
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.id)
        .unwrap_or("gemini");

    match id {
        "tripo3d" => match client
            .get("https://api.tripo3d.ai/v2/openapi/user/balance")
            .bearer_auth(secret)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let val: Value = r.json().await.unwrap_or_default();
                let bal = val["data"]["balance"].as_f64().unwrap_or(0.0);
                let frozen = val["data"]["frozen"].as_f64().unwrap_or(0.0);
                let state = if bal <= 0.0 { "low_credits" } else { "active" };
                (id_static, state.into(), format!("{bal:.0} credits (frozen {frozen:.0})"))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        "gemini" | "gemini_backup" => {
            let url = format!("https://generativelanguage.googleapis.com/v1beta/models?key={secret}");
            match client.get(url).send().await {
                Ok(r) if r.status().is_success() => {
                    let val: Value = r.json().await.unwrap_or_default();
                    let models = val["models"].as_array().map(|a| a.len()).unwrap_or(0);
                    let veo_cnt = val["models"]
                        .as_array()
                        .map(|a| a.iter().filter(|m| m["name"].as_str().unwrap_or("").contains("veo")).count())
                        .unwrap_or(0);
                    let img_cnt = val["models"]
                        .as_array()
                        .map(|a| a.iter().filter(|m| m["name"].as_str().unwrap_or("").contains("imagen")).count())
                        .unwrap_or(0);
                    (
                        id_static,
                        "active".into(),
                        format!("{models} models unlocked ({img_cnt} Imagen, {veo_cnt} Veo) · RPM quota active"),
                    )
                }
                Ok(r) if r.status().as_u16() == 429 => (id_static, "quota_low".into(), "429 quota/rate limit hit — switch to Backup Google Key".into()),
                Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
                Err(e) => (id_static, "network_error".into(), e.to_string()),
            }
        }
        "groq" => match client
            .get("https://api.groq.com/openai/v1/models")
            .bearer_auth(secret)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let rem_req = r
                    .headers()
                    .get("x-ratelimit-remaining-requests")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("active");
                let rem_tok = r
                    .headers()
                    .get("x-ratelimit-remaining-tokens")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("ok");
                (id_static, "active".into(), format!("Remaining reqs/day: {rem_req} · tokens: {rem_tok}"))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        "huggingface" => match client
            .get("https://huggingface.co/api/whoami-v2")
            .bearer_auth(secret)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let val: Value = r.json().await.unwrap_or_default();
                let user = val["name"].as_str().unwrap_or("user");
                let is_pro = val["isPro"].as_bool().unwrap_or(false);
                (id_static, "active".into(), format!("@{user} ({})", if is_pro { "PRO" } else { "Free Tier" }))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        "pexels" => match client
            .get("https://api.pexels.com/v1/curated?per_page=1")
            .header("Authorization", secret)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let rem = r
                    .headers()
                    .get("x-ratelimit-remaining")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("?");
                let lim = r
                    .headers()
                    .get("x-ratelimit-limit")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("20000");
                (id_static, "active".into(), format!("{rem} / {lim} monthly API calls left"))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        "sketchfab" => match client
            .get("https://api.sketchfab.com/v3/me")
            .header("Authorization", format!("Token {secret}"))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let val: Value = r.json().await.unwrap_or_default();
                let user = val["username"].as_str().unwrap_or("connected");
                let acct = val["account"].as_str().unwrap_or("free");
                (id_static, "active".into(), format!("@{user} ({acct})"))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        "hyperframes" => match client
            .get("https://api.heygen.com/v2/user/remaining_quota")
            .header("X-Api-Key", secret)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let val: Value = r.json().await.unwrap_or_default();
                let quota = val["data"]["remaining_quota"].as_i64().unwrap_or(0);
                let state = if quota <= 0 { "low_credits" } else { "active" };
                (id_static, state.into(), format!("{quota} remaining quota units"))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        "meshy" => match client
            .get("https://api.meshy.ai/openapi/v1/balance")
            .bearer_auth(secret)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let val: Value = r.json().await.unwrap_or_default();
                let bal = val["balance"].as_f64().unwrap_or(0.0);
                (id_static, if bal <= 0.0 { "low_credits".into() } else { "active".into() }, format!("{bal:.0} Meshy credits"))
            }
            Ok(r) => (id_static, "invalid_or_expired".into(), format!("HTTP {}", r.status().as_u16())),
            Err(e) => (id_static, "network_error".into(), e.to_string()),
        },
        _ => (id_static, "configured".into(), "Stored encrypted in vault".into()),
    }
}

fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".into();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}
