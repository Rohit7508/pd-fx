# PD-FX

**Fast, memory-safe Rust AI Reel Editing Engine** built for all devices — start with your **Shop WhatsApp QR** on your laptop today, and scale seamlessly to **Meta WhatsApp Cloud API + Mobile 4K PWA + Docker Cloud Workers** for public users.

---

## Architecture Overview

```text
  ANY DEVICE (iPhone, Android, Mac, Windows)
   ├─ Mobile 4K PWA (`/` — Safari Add to Home Screen, zero .ipa needed)
   ├─ Shop WhatsApp QR Sidecar (`whatsapp-qr/` — scan QR on laptop)
   └─ Meta WhatsApp Cloud API Webhook (`/webhooks/whatsapp` — pure Rust)
          │
          ▼  Streaming Upload + Magic-Byte Check + Rate Limit + HMAC
  Rust `pd-fx` Core (`src/main.rs`)
   ├─ Persistent SQLite WAL Queue (`src/db.rs`)
   ├─ Isolated User Workspaces (`workspaces/<user_id>/jobs/<job_id>/input/{main,meme,shop_images,logo,references,normalized}`)
   ├─ Parallel FFmpeg Normalizer (`BT.2020` HDR -> `BT.709` SDR 1080x1920, 1s GOP, `-14 LUFS`)
   └─ Native Rust MCP Server (`pd-fx mcp`) -> Antigravity + HyperFrames + animation-skills
```

---

## Security Features Built Into the Rust Core
- `#![forbid(unsafe_code)]` across the entire crate.
- **Magic-Byte Inspection (`src/security.rs`):** Validates real binary signatures (`ftyp` MP4/MOV/HEIC, JPEG, PNG, WebP, WAV, MP3, OGG, MKV/WebM) and blocks executables (`MZ`, `ELF`, `#!`).
- **Path Traversal Prevention:** Strict `sanitize_id` + `safe_join` sandboxing per `user_id` and `job_id`.
- **Cryptographic Verification:** Constant-time Bearer API token checks, HMAC-SHA256 `X-Hub-Signature-256` on Meta Cloud API webhooks, and HMAC-signed internal QR bridge calls.
- **Per-IP Sliding Window Rate Limiter + Bounded Streaming Uploads.**

---

## Quick Start

### 1. Build & Check Diagnostics
```powershell
copy .env.example .env
cargo test
cargo build --release
.\target\release\pd-fx.exe health
```

### 2. Start the Rust Intake Server + Mobile 4K PWA
```powershell
.\target\release\pd-fx.exe serve
```
Open `http://<your-ip>:3080` on **iPhone Safari / Android Chrome / Laptop** (or expose publicly via `cloudflared tunnel --url http://localhost:3080`).

### 3. Option A — Personal / Shop WhatsApp QR Mode (Instant Laptop Setup)
```powershell
cd whatsapp-qr
npm install
npm start
```
Scan the QR code in **WhatsApp → Linked Devices**. Tag incoming clips with `#meme`, `#shop`, `#logo`, `#ref`, `#main`, save your brand details via `/brand Shop Name | Phone | @handle | Address`, and reply `go <prompt>`.

### 4. Option B — Public Meta WhatsApp Cloud API + Docker
Set `PD_FX_WA_CLOUD_ENABLED=true`, `PD_FX_WA_CLOUD_PHONE_NUMBER_ID`, `PD_FX_WA_CLOUD_ACCESS_TOKEN`, `PD_FX_WA_CLOUD_VERIFY_TOKEN`, `PD_FX_WA_CLOUD_APP_SECRET`, and `PD_FX_API_TOKEN` in `.env`, then deploy anywhere with:
```bash
docker compose up -d --build
```

### 5. Connect to Antigravity MCP
Point your Antigravity plugin `mcp_config.json` to the compiled native binary:
```json
{
  "mcpServers": {
    "pd-fx": {
      "command": "C:\\Users\\rohit\\.gemini\\antigravity\\scratch\\pd-fx\\target\\release\\pd-fx.exe",
      "args": ["mcp"]
    }
  }
}
```
