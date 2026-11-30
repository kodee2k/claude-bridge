use std::{fs, path::PathBuf};

use anyhow::Result;

use crate::{backup::BackupRecorder, claude::BridgePaths};

#[derive(Debug, Default, Clone)]
pub struct PlansImportReport {
    pub found: usize,
    pub imported: usize,
    pub skipped_existing: usize,
}

pub fn import_plans(
    paths: &BridgePaths,
    dry_run: bool,
    overwrite: bool,
    mut backup: Option<&mut BackupRecorder>,
) -> Result<PlansImportReport> {
    let mut report = PlansImportReport::default();
    let src_dir = paths.claude_dir.join("plans");
    if !src_dir.is_dir() {
        return Ok(report);
    }
    let dst_dir = paths.abacus_dir.join("plans");

    let mut files: Vec<PathBuf> = fs::read_dir(&src_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    files.sort();

    for src in files {
        report.found += 1;
        let Some(name) = src.file_name() else {
            continue;
        };
        let dst = dst_dir.join(name);
        if dst.exists() && !overwrite {
            report.skipped_existing += 1;
            continue;
        }
        if !dry_run {
            if let Some(rec) = backup.as_deref_mut() {
                rec.record_file_write(&dst)?;
            }
            fs::create_dir_all(&dst_dir)?;
            fs::copy(&src, &dst)?;
        }
        report.imported += 1;
    }

    Ok(report)
}
