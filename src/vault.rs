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
    pub label: String,
    pub env_var: String,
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
}

pub const SUPPORTED_PROVIDERS: [(&str, &str, &str); 5] = [
    ("gemini", "Gemini API (Veo / Nano Banana / Vision)", "GEMINI_API_KEY"),
    ("tripo3d", "Tripo 3D (AI 3D Model Generation)", "TRIPO_API_KEY"),
    ("hyperframes", "HeyGen / HyperFrames Cloud Render", "HEYGEN_API_KEY"),
    ("wa_cloud", "Meta WhatsApp Cloud API Token", "PD_FX_WA_CLOUD_ACCESS_TOKEN"),
    ("pd_fx_api", "PD-FX Public API Access Token", "PD_FX_API_TOKEN"),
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

        // Derive the mobile-to-laptop transport encryption key from PD_FX_INTERNAL_SECRET
        let mut t_hasher = Sha256::new();
        t_hasher.update(b"pd-fx-mobile-transport-v1:");
        t_hasher.update(internal_secret.as_bytes());
        let transport_key: [u8; 32] = t_hasher.finalize().into();

        let mut map = if vault_path.exists() {
            Self::decrypt_file(&vault_path, &master_key).unwrap_or_default()
        } else {
            PlainVaultMap::default()
        };

        // Seed with current process environment vars if not yet stored in vault
        for (id, _, env_name) in SUPPORTED_PROVIDERS {
            if !map.secrets.contains_key(id)
                && let Ok(v) = std::env::var(env_name)
                && !v.trim().is_empty()
            {
                map.secrets.insert(id.to_string(), v.trim().to_string());
                map.updated_at.insert(id.to_string(), "inherited_env".into());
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

    /// Decrypt an encrypted token payload sent from mobile/desktop (`ChaCha20-Poly1305`),
    /// store it in memory and persist encrypted at rest in `vault.enc.json`.
    pub fn rotate_encrypted_token(
        &self,
        provider_id: &str,
        nonce_b64: &str,
        ciphertext_b64: &str,
    ) -> anyhow::Result<ProviderStatus> {
        if !SUPPORTED_PROVIDERS.iter().any(|(id, _, _)| *id == provider_id) {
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
            guard.updated_at.insert(provider_id.to_string(), now.clone());
            self.persist_locked(&guard)?;
        }
        Ok(self.single_status(provider_id, "updated (encrypted)", None))
    }

    pub fn get_secret(&self, provider_id: &str) -> Option<String> {
        let guard = self.cache.read().ok()?;
        guard.secrets.get(provider_id).cloned()
    }

    /// Return masked status list (never exposes plaintext API keys!).
    pub fn list_masked_statuses(&self) -> Vec<ProviderStatus> {
        SUPPORTED_PROVIDERS
            .iter()
            .map(|(id, _, _)| self.single_status(id, "ready", None))
            .collect()
    }

    /// Query live API endpoints (when key exists) to report remaining credits/validity.
    pub async fn check_live_balances(&self, http: &reqwest::Client) -> Vec<ProviderStatus> {
        let mut results = Vec::new();
        for (id, _, _) in SUPPORTED_PROVIDERS {
            let Some(secret) = self.get_secret(id) else {
                results.push(self.single_status(id, "missing_key", Some("Not configured".into())));
                continue;
            };

            let (status, quota) = match id {
                "tripo3d" => {
                    match http
                        .get("https://api.tripo3d.ai/v2/openapi/user/balance")
                        .bearer_auth(&secret)
                        .send()
                        .await
                    {
                        Ok(r) if r.status().is_success() => {
                            let val: Value = r.json().await.unwrap_or_default();
                            let bal = val["data"]["balance"].as_f64().unwrap_or(0.0);
                            let frozen = val["data"]["frozen"].as_f64().unwrap_or(0.0);
                            let state = if bal <= 0.0 { "low_credits" } else { "active" };
                            (state.to_string(), Some(format!("{bal:.0} credits (frozen {frozen:.0})")))
                        }
                        Ok(r) => ("invalid_or_expired".to_string(), Some(format!("HTTP {}", r.status().as_u16()))),
                        Err(e) => ("network_error".to_string(), Some(e.to_string())),
                    }
                }
                "gemini" => {
                    let url = format!("https://generativelanguage.googleapis.com/v1beta/models?key={secret}");
                    match http.get(url).send().await {
                        Ok(r) if r.status().is_success() => ("active".into(), Some("Key valid · Gemini API reachable".into())),
                        Ok(r) if r.status().as_u16() == 429 => ("quota_low".into(), Some("Rate limit / Quota exceeded (429)".into())),
                        Ok(r) => ("invalid_or_expired".into(), Some(format!("HTTP {}", r.status().as_u16()))),
                        Err(e) => ("network_error".into(), Some(e.to_string())),
                    }
                }
                _ => ("configured".into(), Some("Stored encrypted in vault".into())),
            };

            results.push(self.single_status(id, &status, quota));
        }
        results
    }

    /// Helper to encrypt any payload with the transport key (useful in tests & CLI pairing checks).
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
        let (label, env_var) = SUPPORTED_PROVIDERS
            .iter()
            .find(|(id, _, _)| *id == provider_id)
            .map(|(_, l, e)| (*l, *e))
            .unwrap_or((provider_id, ""));

        let guard = self.cache.read().ok();
        let raw = guard.as_ref().and_then(|g| g.secrets.get(provider_id)).cloned();
        let updated_at = guard.as_ref().and_then(|g| g.updated_at.get(provider_id)).cloned();

        let configured = raw.as_ref().map(|s| !s.is_empty()).unwrap_or(false);
        let masked_preview = raw.map(|s| mask_secret(&s)).unwrap_or_else(|| "Not set".into());

        ProviderStatus {
            id: provider_id.into(),
            label: label.into(),
            env_var: env_var.into(),
            configured,
            masked_preview,
            live_status: if configured { live_status.into() } else { "missing_key".into() },
            balance_or_quota,
            updated_at,
        }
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

fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".into();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}
