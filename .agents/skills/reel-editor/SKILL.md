---
name: reel-editor
description: Autonomous, token-optimized AI reel editor workflow backed by the native Rust `pd-fx` MCP server, 1-3 min CRF-16 parallel HyperFrames rendering, live mobile SSE previews, encrypted token vault, local user editing memory, and the 5-phase `video-editor-system` editing methodology.
---

# PD-FX Reel Editor Workflow (Fast Render + Token Saver + 5-Phase System)

> **Always pair with `video-editor-system/SKILL.md`:** Never add random effects. Analyze first, research context, justify every animation, match lighting/color, and sync sound carefully.

1. **Claim Job in 1 Call (Save Tokens):**
   - Call `list_pending_jobs` -> `get_job_details(jobId)` (returns compact asset durations/resolutions, user-pinned `selected_sfx`, `recommended_render` flags, `brandKit`, and learned `user_memory` rules).
   - Call `update_job_status(jobId, "editing", "Phase 1: Analyzing video & audio")`.
2. **Phase 1 & 2 — Deep Analysis & Context Research (`video-editor-system`):**
   - Analyze scenes, colors, motion, objects, and narration transcript (`hyperframes transcribe` / Whisper / Vision).
   - Research the exact product/topic/offer (specs, real mechanism/teardown, selling points, reference imagery) before designing a single animation.
3. **Phase 3 — Justified Animation Planning:**
   - Apply all three checks (**Relevance**, **Clarity**, **Taste**) to every candidate animation. Fewer, sharper, narration-synced animations beat random clutter.
   - Use all uploaded assets (`main`, `meme`, `shop_images`, `models` `.glb`/`.gltf`, `logo`, `references`, `audio`) using pre-normalized `path` files.
   - Blend procedural Three.js `animation-skills` (`/vox`, `/breakdown`, `/ps2`, `/minecraft`, `/sims`, `/map-route`, `/graph`, `/anthropic`) + `tripo-3d` / `gemini-api` / `hyperframes-registry` 3D blocks where justified.
4. **Phase 4 — Generation, Compositing & Live Phone Preview:**
   - Match lighting, color temperature, and palette to source footage; preserve original footage without unintended crops/alterations.
   - Capture keyframe PNG snapshots (`npx hyperframes snapshot`) or quick draft clips and call `publish_live_preview(jobId, previewImagePath, previewVideoPath, progressPercent, statusMessage)` so the user sees live progress on Desktop & Phone.
   - If requested visually, open inside the HyperFrames Desktop App via `npx hyperframes open "<paths.projectDir>"`.
5. **Phase 5 — Sound Design, 1–3 Min CRF-16 Export & Delivery:**
   - Include `selected_sfx` tracks pinned in the Web Studio plus `search_sfx_library` hits.
   - Mix cleanly: SFX max `0.3` relative to narration, **lead SFX by 2 frames (`66ms`)**, **tail `0.3s`**, duck BGM by `3–6 dB` during speech/animations, target `-14 LUFS` with zero clipping.
   - Run `npx hyperframes check --json` first, then render using `recommended_render.cli_flags` (e.g. `npx hyperframes render --fps 30 --quality looks --workers 6 --page-side-compositing -o "<paths.outputDir>/final-reel.mp4"`).
6. **Save Learned Experience & Deliver:**
   - Call `save_user_memory(userId, key, value)` to store learned pacing/style rules into `workspaces/memory/<userId>.json` + SQLite.
   - Call `deliver_video_to_user(jobId, outputVideoPath, summaryNote)` to stream the final MP4 back to WhatsApp & the Studio Monitor.
