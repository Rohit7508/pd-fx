use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;
use tokio::sync::OnceCell;

static FAST_H264_ENCODER: OnceCell<String> = OnceCell::const_new();

/// Probe which GPU H.264 encoder works cleanly on this host (`h264_nvenc`, `h264_amf`, `h264_qsv`), else `libx264`.
pub async fn detect_fast_h264_encoder() -> &'static str {
    FAST_H264_ENCODER
        .get_or_init(|| async {
            for enc in ["h264_nvenc", "h264_amf", "h264_qsv"] {
                let ok = Command::new("ffmpeg")
                    .args([
                        "-v", "quiet",
                        "-f", "lavfi",
                        "-i", "color=black:s=128x128:d=0.1",
                        "-c:v", enc,
                        "-f", "null",
                        "-",
                    ])
                    .output()
                    .await
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if ok {
                    return enc.to_string();
                }
            }
            "libx264".to_string()
        })
        .await
        .as_str()
}

/// Optimal HyperFrames render settings tuned for 1-3 minute high-quality (CRF 16) exports.
pub async fn recommended_render_profile() -> Value {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let workers = (cores / 2).clamp(2, 6);
    let hw_encoder = detect_fast_h264_encoder().await;
    json!({
        "workers": workers,
        "quality": "looks",
        "fps": 30,
        "page_side_compositing": true,
        "hw_encoder": hw_encoder,
        "cli_flags": format!("--fps 30 --quality looks --workers {workers} --page-side-compositing")
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaProbeInfo {
    pub ok: bool,
    pub duration_sec: Option<f64>,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub codec: Option<String>,
    pub color_transfer: Option<String>,
    pub color_space: Option<String>,
    pub is_hdr: bool,
    pub has_audio: bool,
    pub error: Option<String>,
}

/// Probe media streams cleanly using `ffprobe` with strict argument array (no shell).
pub async fn probe_media(path: &Path) -> MediaProbeInfo {
    let output = Command::new("ffprobe")
        .args(["-v", "quiet", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .output()
        .await;

    let Ok(out) = output else {
        return MediaProbeInfo {
            ok: false,
            error: Some("failed to execute ffprobe".into()),
            ..Default::default()
        };
    };

    if !out.status.success() {
        return MediaProbeInfo {
            ok: false,
            error: Some(String::from_utf8_lossy(&out.stderr).to_string()),
            ..Default::default()
        };
    }

    let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) else {
        return MediaProbeInfo {
            ok: false,
            error: Some("invalid ffprobe json".into()),
            ..Default::default()
        };
    };

    let streams = val.get("streams").and_then(|s| s.as_array());
    let v_stream = streams.and_then(|arr| {
        arr.iter()
            .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"))
    });
    let a_stream = streams.and_then(|arr| {
        arr.iter()
            .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("audio"))
    });

    let color_transfer = v_stream
        .and_then(|s| s.get("color_transfer").and_then(|v| v.as_str()))
        .map(ToString::to_string);
    let color_space = v_stream
        .and_then(|s| s.get("color_space").and_then(|v| v.as_str()))
        .map(ToString::to_string);

    let is_hdr = matches!(color_transfer.as_deref(), Some("arib-std-b67" | "smpte2084"))
        || matches!(color_space.as_deref(), Some("bt2020nc"));

    let duration_sec = val
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse::<f64>().ok());

    MediaProbeInfo {
        ok: true,
        duration_sec,
        width: v_stream.and_then(|s| s.get("width").and_then(|v| v.as_u64())),
        height: v_stream.and_then(|s| s.get("height").and_then(|v| v.as_u64())),
        codec: v_stream
            .and_then(|s| s.get("codec_name").and_then(|v| v.as_str()))
            .map(ToString::to_string),
        color_transfer,
        color_space,
        is_hdr,
        has_audio: a_stream.is_some(),
        error: None,
    }
}

/// Normalize video/image/audio asset into 1080x1920 BT.709 SDR + 1s GOP + -14 LUFS loudness.
pub async fn normalize_asset_file(
    slot: &str,
    raw_path: &Path,
    normalized_dir: &Path,
    enabled: bool,
) -> (PathBuf, MediaProbeInfo) {
    let probe = probe_media(raw_path).await;
    if !enabled || !raw_path.exists() {
        return (raw_path.to_path_buf(), probe);
    }
    let _ = tokio::fs::create_dir_all(normalized_dir).await;

    let ext = raw_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = raw_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");

    match ext.as_str() {
        "mov" | "mp4" | "m4v" | "mkv" | "webm" | "avi" => {
            let out_path = normalized_dir.join(format!("{slot}_{stem}_sdr.mp4"));
            let scale = "scale=1080:1920:force_original_aspect_ratio=decrease,pad=1080:1920:(ow-iw)/2:(oh-ih)/2:black";
            let vf = if probe.is_hdr {
                format!(
                    "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p,{scale}"
                )
            } else {
                format!("format=yuv420p,{scale}")
            };

            let enc = detect_fast_h264_encoder().await;
            let mut cmd = Command::new("ffmpeg");
            cmd.arg("-y").arg("-i").arg(raw_path).args([
                "-vf",
                &vf,
                "-r",
                "30",
                "-g",
                "30",
                "-keyint_min",
                "30",
                "-c:v",
                enc,
            ]);
            match enc {
                "h264_amf" => cmd.args(["-quality", "quality", "-rc", "cqp", "-qp_i", "16", "-qp_p", "16"]),
                "h264_nvenc" => cmd.args(["-preset", "p4", "-cq", "16"]),
                "h264_qsv" => cmd.args(["-global_quality", "16"]),
                _ => cmd.args(["-preset", "fast", "-crf", "16"]),
            };
            cmd.args(["-pix_fmt", "yuv420p"]);
            if probe.has_audio {
                cmd.args(["-af", "loudnorm=I=-14:TP=-1.5:LRA=11", "-c:a", "aac", "-b:a", "192k"]);
            } else {
                cmd.arg("-an");
            }
            cmd.args(["-movflags", "+faststart"]).arg(&out_path);

            match cmd.output().await {
                Ok(out) if out.status.success() => (out_path, probe),
                _ => (raw_path.to_path_buf(), probe),
            }
        }
        "jpg" | "jpeg" | "png" | "webp" | "heic" | "heif" => {
            let out_ext = if ext == "png" { "png" } else { "jpg" };
            let out_path = normalized_dir.join(format!("{slot}_{stem}.{out_ext}"));
            let mut src_for_scale = raw_path.to_path_buf();
            let mut tmp_jpg = None;

            if ext == "heic" || ext == "heif" {
                let decoded = normalized_dir.join(format!("{stem}_tmp_decoded.jpg"));
                if let Ok(o) = Command::new("ffmpeg").arg("-y").arg("-i").arg(raw_path).arg(&decoded).output().await
                    && o.status.success()
                {
                    src_for_scale = decoded.clone();
                    tmp_jpg = Some(decoded);
                }
            }

            let ok = Command::new("ffmpeg")
                .arg("-y")
                .arg("-i")
                .arg(&src_for_scale)
                .args(["-vf", "scale=1080:1920:force_original_aspect_ratio=decrease"])
                .arg(&out_path)
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);

            if let Some(tmp) = tmp_jpg {
                let _ = tokio::fs::remove_file(tmp).await;
            }
            if ok { (out_path, probe) } else { (raw_path.to_path_buf(), probe) }
        }
        "mp3" | "wav" | "m4a" | "aac" | "ogg" | "opus" => {
            let out_path = normalized_dir.join(format!("{slot}_{stem}.mp3"));
            let ok = Command::new("ffmpeg")
                .arg("-y")
                .arg("-i")
                .arg(raw_path)
                .args(["-af", "loudnorm=I=-16:TP=-1.5", "-c:a", "libmp3lame", "-b:a", "192k"])
                .arg(&out_path)
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok { (out_path, probe) } else { (raw_path.to_path_buf(), probe) }
        }
        _ => (raw_path.to_path_buf(), probe),
    }
}
