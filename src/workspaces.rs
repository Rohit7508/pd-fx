use std::fs;
use std::path::{Path, PathBuf};

use crate::security::{safe_join, sanitize_id};

pub const ASSET_SLOTS: [&str; 7] = ["main", "meme", "shop_images", "logo", "models", "references", "audio"];

pub fn normalize_slot(slot: &str) -> &'static str {
    match slot.trim().to_ascii_lowercase().as_str() {
        "main" => "main",
        "meme" => "meme",
        "shop_images" | "shop" => "shop_images",
        "logo" => "logo",
        "models" | "model" | "3d" => "models",
        "audio" => "audio",
        _ => "references",
    }
}

#[derive(Debug, Clone)]
pub struct JobWorkspacePaths {
    pub user_id: String,
    pub job_id: String,
    pub job_root: PathBuf,
    pub input_root: PathBuf,
    pub normalized_dir: PathBuf,
    pub previews_dir: PathBuf,
    pub project_dir: PathBuf,
    pub output_dir: PathBuf,
}

pub fn user_brand_logo_dir(workspaces_dir: &Path, user_id: &str) -> anyhow::Result<PathBuf> {
    let safe_user = sanitize_id(user_id, "guest");
    let dir = safe_join(workspaces_dir, &[&safe_user, "brand_kit", "logo"])?;
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn ensure_job_workspace(workspaces_dir: &Path, user_id: &str, job_id: &str) -> anyhow::Result<JobWorkspacePaths> {
    let safe_user = sanitize_id(user_id, "guest");
    let safe_job = sanitize_id(job_id, "job");
    let job_root = safe_join(workspaces_dir, &[&safe_user, "jobs", &safe_job])?;
    let input_root = job_root.join("input");
    let normalized_dir = input_root.join("normalized");
    let previews_dir = job_root.join("previews");
    let project_dir = job_root.join("project");
    let output_dir = job_root.join("output");

    for slot in ASSET_SLOTS {
        fs::create_dir_all(input_root.join(slot))?;
    }
    fs::create_dir_all(&normalized_dir)?;
    fs::create_dir_all(&previews_dir)?;
    fs::create_dir_all(&project_dir)?;
    fs::create_dir_all(&output_dir)?;

    Ok(JobWorkspacePaths {
        user_id: safe_user,
        job_id: safe_job,
        job_root,
        input_root,
        normalized_dir,
        previews_dir,
        project_dir,
        output_dir,
    })
}
