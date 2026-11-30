use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use crate::{
    backup::BackupRecorder,
    claude::{BridgePaths, load_project_path_map},
};

#[derive(Debug, Default, Clone)]
pub struct SkillsImportReport {
    pub found: usize,
    pub imported: usize,
    pub skipped_existing: usize,
    pub invalid: usize,
    pub names: Vec<String>,
}

pub fn import_skills(
    paths: &BridgePaths,
    dry_run: bool,
    overwrite: bool,
    project_filter: Option<&Path>,
    mut backup: Option<&mut BackupRecorder>,
) -> Result<SkillsImportReport> {
    let mut report = SkillsImportReport::default();

    // 1. User-level skills: ~/.claude/skills/* -> ~/.abacus/skills/*
    if project_filter.is_none() {
        let src_root = paths.claude_dir.join("skills");
        let dst_root = paths.abacus_dir.join("skills");
        import_skill_root(
            &src_root,
            &dst_root,
            dry_run,
            overwrite,
            backup.as_deref_mut(),
            &mut report,
        )?;
    }

    // 2. Project-level skills: <project>/.claude/skills/* -> <project>/.abacus/skills/*
    let project_map = load_project_path_map(&paths.claude_json);
    let unique_projects: BTreeSet<PathBuf> = project_map.into_values().collect();
    for project in unique_projects {
        if let Some(filter) = project_filter {
            if project != filter {
                continue;
            }
        }
        if !project.is_dir() {
            continue;
        }
        let src_root = project.join(".claude").join("skills");
        if src_root.is_dir() {
            let dst_root = project.join(".abacus").join("skills");
            import_skill_root(
                &src_root,
                &dst_root,
                dry_run,
                overwrite,
                backup.as_deref_mut(),
                &mut report,
            )?;
        }
    }

    Ok(report)
}

fn import_skill_root(
    src_root: &Path,
    dst_root: &Path,
    dry_run: bool,
    overwrite: bool,
    mut backup: Option<&mut BackupRecorder>,
    report: &mut SkillsImportReport,
) -> Result<()> {
    if !src_root.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(src_root)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    for entry in entries {
        let Ok(resolved) = entry.canonicalize() else {
            continue;
        };
        if !resolved.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        report.found += 1;

        if !resolved.join("SKILL.md").is_file() {
            report.invalid += 1;
            continue;
        }

        let target = dst_root.join(name);
        if target.exists() && !overwrite {
            report.skipped_existing += 1;
            continue;
        }

        if !dry_run {
            if let Some(rec) = backup.as_deref_mut() {
                rec.record_dir_write(&target)?;
            }
            copy_dir_recursive(&resolved, &target, overwrite)
                .with_context(|| format!("could not copy skill `{name}`"))?;
        }
        report.imported += 1;
        report.names.push(name.to_owned());
    }

    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path, overwrite: bool) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path, overwrite)?;
        } else if src_path.is_file() {
            if !dst_path.exists() || overwrite {
                fs::copy(&src_path, &dst_path)?;
            }
        }
    }
    Ok(())
}
