# Review — Phone Doctor Phagwara 50 s Multi-Style Edit

## What was built & inspected
- Combined all requested elements into a 50.0 s, 9:16 (1080×1920, 30 fps) HyperFrames project:
  - **Real Human Voice & Footage:** Normalized & cropped 3 segments of `IMG_0016.MOV` (Punjabi talking head on 18 Pro / 18 Pro Max ₹7,000 down, 12 EMI, ICICI Credit Card 24 EMI, Sherpur Road Phagwara location), `shop crowd video.MOV` & `shop crowd video 2.MOV`, `front side*.HEIC`, `logo.jpg`, and 4 meme reaction clips placed cleanly between spoken segments.
  - **Repo Animation Styles Used:** `/ps2` + `/sims` (`opener-retro.html`, `mission-unlock.html`), `/minecraft` (`cutaway-minecraft.html`), `/breakdown` (`cutaway-breakdown.html`), `/graph` (`cutaway-graph.html`), `/vox` (`cutaway-vox.html`), `/map-route` (`cutaway-map.html`), `/anthropic` (`horizon-strip.html`), plus synced offline SFX and burned-in captions.
- **Checks & Fixes:**
  - Verified `hyperframes check --json` passed (`ok: true`, 0 errors).
  - Visually inspected 14-frame contact sheets across all styles; fixed `#vx-pin`/`#vx-cut` overlap in `cutaway-vox.html`, shifted the 3D phone left in `cutaway-breakdown.html` so callouts sit on clean dark studio space, added `immediateRender: false` on repeated `#vid-main-1` zoom tweens, and adjusted `brand-finale.html` timing so the handle holds > 2 s.
- **Not yet checked by ear:** Audio levels of spoken segments, meme audio, and SFX cues are normalized via `ffmpeg` (`-14 LUFS`) and placed by timestamp, not auditioned by ear.
