use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use chrono::Utc;
use uuid::Uuid;

use crate::{
    abacus::{AbacusMemory, AbacusMemoryFile, MEMORY_FILE_VERSION, atomic_write},
    backup::BackupRecorder,
    claude::{BridgePaths, fallback_decode_project_dir, load_project_path_map},
};

#[derive(Debug, Default, Clone)]
pub struct MemoryImportReport {
    pub files_found: usize,
    pub imported: usize,
    pub skipped_existing: usize,
    pub skipped_empty: usize,
}

pub fn import_memories(
    paths: &BridgePaths,
    dry_run: bool,
    overwrite: bool,
    project_filter: Option<&Path>,
    backup: Option<&mut BackupRecorder>,
) -> Result<MemoryImportReport> {
    let mut report = MemoryImportReport::default();
    let projects_dir = paths.claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return Ok(report);
    }

    let project_map = load_project_path_map(&paths.claude_json);
    let memories_path = paths.abacus_dir.join("memories.json");

    let mut store: AbacusMemoryFile = if memories_path.is_file() {
        let raw = fs::read_to_string(&memories_path)
            .with_context(|| format!("could not read {}", memories_path.display()))?;
        serde_json::from_str(&raw).unwrap_or_default()
    } else {
        AbacusMemoryFile::default()
    };
    store.version = MEMORY_FILE_VERSION;

    let mut existing_keys: HashSet<(Option<String>, String)> = store
        .memories
        .iter()
        .map(|m| (m.workspace.clone(), m.title.clone()))
        .collect();

    let mut proj_dirs: Vec<PathBuf> = fs::read_dir(&projects_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    proj_dirs.sort();

    let mut modified = false;

    for proj_dir in proj_dirs {
        let mem_dir = proj_dir.join("memory");
        if !mem_dir.is_dir() {
            continue;
        }
        let encoded = proj_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let workspace = project_map
            .get(encoded)
            .cloned()
            .unwrap_or_else(|| fallback_decode_project_dir(encoded));

        if let Some(filter) = project_filter {
            if workspace != filter {
                continue;
            }
        }

        let workspace_str = Some(workspace.to_string_lossy().into_owned());
        let mut md_files: Vec<PathBuf> = fs::read_dir(&mem_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md"))
            .collect();
        md_files.sort();

        for md_path in md_files {
            report.files_found += 1;
            let Ok(content) = fs::read_to_string(&md_path) else {
                continue;
            };
            let trimmed = content.trim();
            if trimmed.is_empty() {
                report.skipped_empty += 1;
                continue;
            }

            let stem = md_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Memory");
            let entries = split_memory_sections(stem, trimmed);

            for (title, body) in entries {
                let key = (workspace_str.clone(), title.clone());
                if existing_keys.contains(&key) {
                    if overwrite {
                        store.memories.retain(|m| {
                            !(m.workspace == workspace_str && m.title == title)
                        });
                    } else {
                        report.skipped_existing += 1;
                        continue;
                    }
                }
                existing_keys.insert(key);
                let now = Utc::now();
                store.memories.push(AbacusMemory {
                    id: Uuid::new_v4(),
                    title,
                    body,
                    workspace: workspace_str.clone(),
                    created_at: now,
                    updated_at: now,
                });
                report.imported += 1;
                modified = true;
            }
        }
    }

    if modified && !dry_run {
        if let Some(rec) = backup {
            rec.record_file_write(&memories_path)?;
        }
        let encoded = serde_json::to_vec_pretty(&store)
            .context("could not encode abacus memories.json")?;
        atomic_write(&memories_path, &encoded)?;
    }

    Ok(report)
}

/// If a memory file is short (<= 1200 chars), keep it as a single memory.
/// If longer, split on `## ` headings so each section fits Abacus's 1200-char memory budget.
fn split_memory_sections(stem: &str, content: &str) -> Vec<(String, String)> {
    let default_title = if stem.eq_ignore_ascii_case("MEMORY") {
        "Claude Code Memory".to_owned()
    } else {
        format!("Claude Code: {stem}")
    };

    if content.chars().count() <= 1200 {
        return vec![(default_title, content.to_owned())];
    }

    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_title = default_title.clone();
    let mut current_lines: Vec<&str> = Vec::new();

    for line in content.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            let body = current_lines.join("\n").trim().to_owned();
            if !body.is_empty() {
                sections.push((current_title.clone(), body));
            }
            current_title = format!("Claude Code: {}", heading.trim());
            current_lines.clear();
        } else {
            current_lines.push(line);
        }
    }
    let tail = current_lines.join("\n").trim().to_owned();
    if !tail.is_empty() {
        sections.push((current_title, tail));
    }

    if sections.is_empty() {
        vec![(default_title, content.to_owned())]
    } else {
        sections
    }
}
