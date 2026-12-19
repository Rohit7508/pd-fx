use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct SfxItem {
    pub name: String,
    pub kind: String,
    pub category: String,
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SfxSearchResult {
    pub exists: bool,
    pub root: String,
    pub total_in_library: usize,
    pub matched_count: usize,
    pub categories: Vec<String>,
    pub credits_path: Option<String>,
    pub items: Vec<SfxItem>,
}

pub fn search_sfx_library(
    sfx_root: &Path,
    query: Option<&str>,
    kind: Option<&str>,
    category: Option<&str>,
    limit: usize,
) -> SfxSearchResult {
    if !sfx_root.exists() {
        return SfxSearchResult {
            exists: false,
            root: sfx_root.display().to_string(),
            total_in_library: 0,
            matched_count: 0,
            categories: Vec::new(),
            credits_path: None,
            items: Vec::new(),
        };
    }

    let mut all_items = Vec::new();
    let mut cats = BTreeSet::new();

    walk_audio_dir(&sfx_root.join("sfx"), "sfx", None, &mut all_items, &mut cats);
    walk_audio_dir(&sfx_root.join("music"), "music", Some("music"), &mut all_items, &mut cats);
    if all_items.is_empty() {
        walk_audio_dir(sfx_root, "sfx", None, &mut all_items, &mut cats);
    }

    let q_lower = query.unwrap_or("").trim().to_ascii_lowercase();
    let kind_lower = kind.map(|s| s.trim().to_ascii_lowercase());
    let cat_lower = category.map(|s| s.trim().to_ascii_lowercase());

    let matched: Vec<SfxItem> = all_items
        .iter()
        .filter(|item| {
            if let Some(ref k) = kind_lower
                && !k.is_empty()
                && item.kind != *k
            {
                return false;
            }
            if let Some(ref c) = cat_lower
                && !c.is_empty()
                && item.category.to_ascii_lowercase() != *c
            {
                return false;
            }
            if !q_lower.is_empty() {
                let hay = format!("{} {} {}", item.name, item.category, item.kind).to_ascii_lowercase();
                return hay.contains(&q_lower);
            }
            true
        })
        .cloned()
        .collect();

    let credits = sfx_root.join("CREDITS.md");
    SfxSearchResult {
        exists: true,
        root: sfx_root.display().to_string(),
        total_in_library: all_items.len(),
        matched_count: matched.len(),
        categories: cats.into_iter().collect(),
        credits_path: credits.exists().then(|| credits.display().to_string()),
        items: matched.into_iter().take(limit.clamp(1, 100)).collect(),
    }
}

fn walk_audio_dir(
    dir: &Path,
    kind: &str,
    cat_hint: Option<&str>,
    out: &mut Vec<SfxItem>,
    cats: &mut BTreeSet<String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let sub = entry.file_name().to_string_lossy().to_string();
            walk_audio_dir(&path, kind, Some(&sub), out, cats);
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "mp3" | "wav" | "ogg" | "m4a" | "aac") {
                let name = entry.file_name().to_string_lossy().to_string();
                let category = cat_hint.map(ToString::to_string).unwrap_or_else(|| infer_category(&name));
                cats.insert(category.clone());
                let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(SfxItem {
                    name,
                    kind: kind.to_string(),
                    category,
                    path: path.display().to_string(),
                    size_bytes,
                });
            }
        }
    }
}

fn infer_category(name: &str) -> String {
    let l = name.to_ascii_lowercase();
    if l.contains("whoosh") || l.contains("swoosh") {
        "whoosh".into()
    } else if l.contains("boom") || l.contains("impact") || l.contains("hit") || l.contains("slam") {
        "impact".into()
    } else if l.contains("riser") || l.contains("rise") || l.contains("swell") {
        "riser".into()
    } else if l.contains("pop") || l.contains("click") || l.contains("ui") || l.contains("blip") {
        "ui".into()
    } else if l.contains("glitch") || l.contains("static") || l.contains("zap") {
        "glitch".into()
    } else if l.contains("camera") || l.contains("shutter") {
        "camera".into()
    } else if l.contains("meme") || l.contains("vine") || l.contains("horn") {
        "meme".into()
    } else {
        "general".into()
    }
}
