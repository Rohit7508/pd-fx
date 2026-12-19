---
name: reel-editor
description: Autonomous AI reel editor workflow backed by the native Rust `pd-fx` MCP server, SQLite queue, FFmpeg HDR->SDR normalizer, HyperFrames, and animation-skills.
---

# PD-FX Reel Editor Workflow

1. Call `list_pending_jobs` (or use the triggered `jobId`) via `pd-fx` MCP.
2. Call `get_job_details(jobId)` to read `prompt`, `brandKit`, `assets` (`normalized_path`), and `paths`.
3. Call `update_job_status(jobId, "editing", "Building storyboard & animations")` so the phone/WhatsApp user sees live status.
4. Call `search_sfx_library` to select background music + SFX hits.
5. Build the `1080x1920` `@30fps` HyperFrames project inside `paths.projectDir` using `animation-skills` (`/vox`, `/breakdown`, `/graph`, `/map-route`, `/ps2`, `/sims`, `/minecraft`, `/anthropic`).
6. Run `npx hyperframes check --json`, render `paths.outputDir/final-reel.mp4`, inspect frame PNGs + audio loudness (`-14 LUFS`, 0 clipping).
7. Call `deliver_video_to_user(jobId, outputVideoPath, summaryNote)` so Rust `pd-fx` pushes the final MP4 straight to WhatsApp QR / Cloud API & Mobile PWA.
