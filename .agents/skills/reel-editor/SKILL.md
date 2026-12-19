---
name: reel-editor
description: Autonomous, token-optimized AI reel editor workflow backed by the native Rust `pd-fx` MCP server, 1-3 min CRF-16 parallel HyperFrames rendering, live mobile SSE previews, encrypted token vault, and local user editing memory.
---

# PD-FX Reel Editor Workflow (Fast Render + Token Saver)

1. **Claim Job in 1 Call (Save Tokens):**
   - Call `list_pending_jobs` -> `get_job_details(jobId)` (this already returns your compact asset durations/resolutions, user-pinned `selected_sfx`, `recommended_render` flags, `brandKit`, and learned `user_memory` rules — avoid redundant file scanning!).
   - Call `update_job_status(jobId, "editing", "Inspecting assets & applying user style memory")`.
2. **Use Every Reference, SFX & 3D Element:**
   - Apply all assets uploaded in `main`, `meme`, `shop_images`, `models` (`.glb`/`.gltf`), `logo`, and `references` (using pre-normalized `path` files — zero slow HDR re-conversion!).
   - Include any `selected_sfx` tracks picked in the Web Studio, plus `search_sfx_library` hits.
   - Blend procedural Three.js `animation-skills` (`/vox`, `/breakdown`, `/ps2`, `/minecraft`, `/sims`, `/map-route`, `/graph`, `/anthropic`) + `tripo-3d` / `gemini-api` / `hyperframes-registry` 3D blocks cleanly.
3. **Stream Live Output to Phone While Editing:**
   - Capture keyframe PNG snapshots (`npx hyperframes snapshot`) or quick draft clips and call `publish_live_preview(jobId, previewImagePath, previewVideoPath, progressPercent, statusMessage)` so the user sees live progress on Desktop & Phone immediately.
   - If the user clicks **Open HyperFrames App** or asks visually, run `npx hyperframes open "<paths.projectDir>"`.
4. **1–3 Minute High-Quality Export (Zero Quality Loss):**
   - Always check `npx hyperframes check --json` first.
   - Render using `recommended_render.cli_flags` (e.g. `npx hyperframes render --fps 30 --quality looks --workers 6 --page-side-compositing -o "<paths.outputDir>/final-reel.mp4"`). **`--quality looks` preserves crisp CRF-16 quality while `--workers 6 --page-side-compositing` keeps renders to ~1–3 minutes instead of multi-hour single-thread runs!**
5. **Save Learned Experience & Deliver:**
   - Call `save_user_memory(userId, key, value)` whenever you discover what pacing, camera angle, caption style, or music vibe the user prefers.
   - Call `deliver_video_to_user(jobId, outputVideoPath, summaryNote)` to stream the final MP4 back to WhatsApp & the Studio Monitor.
