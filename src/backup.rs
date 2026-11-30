use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::abacus::atomic_write;

pub const BACKUPS_DIR_NAME: &str = ".claude-bridge-backups";
const MANIFEST_NAME: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub abacus_dir: PathBuf,
    pub entries: Vec<BackupEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackupEntry {
    /// A file that did not exist before import; undo deletes it.
    CreatedFile { path: PathBuf },
    /// A directory that did not exist before import; undo removes it recursively.
    CreatedDir { path: PathBuf },
    /// A file that existed before import; original bytes saved at `backup_rel` inside the backup dir.
    OverwrittenFile {
        path: PathBuf,
        backup_rel: PathBuf,
    },
    /// A directory that existed before import; original dir saved at `backup_rel` inside the backup dir.
    OverwrittenDir {
        path: PathBuf,
        backup_rel: PathBuf,
    },
}

/// Records pre-import state and saves backups of any overwritten files/directories.
pub struct BackupRecorder {
    backup_dir: PathBuf,
    manifest: BackupManifest,
    counter: usize,
    active: bool,
}

impl BackupRecorder {
    pub fn new(abacus_dir: &Path) -> Self {
        let now = Utc::now();
        let short = &Uuid::new_v4().to_string()[..8];
        let id = format!("{}-{}", now.format("%Y%m%d-%H%M%S"), short);
        let backup_dir = abacus_dir.join(BACKUPS_DIR_NAME).join(&id);
        Self {
            backup_dir,
            manifest: BackupManifest {
                version: 1,
                id,
                created_at: now,
                abacus_dir: abacus_dir.to_path_buf(),
                entries: Vec::new(),
            },
            counter: 0,
            active: false,
        }
    }

    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    pub fn entry_count(&self) -> usize {
        self.manifest.entries.len()
    }

    /// Call BEFORE writing/creating a file at `target`.
    pub fn record_file_write(&mut self, target: &Path) -> Result<()> {
        if target.exists() {
            self.counter += 1;
            let rel = PathBuf::from(format!(
                "files/{:05}_{}",
                self.counter,
                target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
            ));
            let dst = self.backup_dir.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(target, &dst).with_context(|| {
                format!(
                    "could not back up {} to {}",
                    target.display(),
                    dst.display()
                )
            })?;
            self.manifest.entries.push(BackupEntry::OverwrittenFile {
                path: target.to_path_buf(),
                backup_rel: rel,
            });
        } else {
            self.manifest.entries.push(BackupEntry::CreatedFile {
                path: target.to_path_buf(),
            });
        }
        self.active = true;
        Ok(())
    }

    /// Call BEFORE creating or overwriting a directory at `target` (e.g. a skill directory).
    pub fn record_dir_write(&mut self, target: &Path) -> Result<()> {
        if target.exists() {
            self.counter += 1;
            let rel = PathBuf::from(format!(
                "dirs/{:05}_{}",
                self.counter,
                target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("dir")
            ));
            let dst = self.backup_dir.join(&rel);
            copy_dir_all(target, &dst)?;
            self.manifest.entries.push(BackupEntry::OverwrittenDir {
                path: target.to_path_buf(),
                backup_rel: rel,
            });
        } else {
            self.manifest.entries.push(BackupEntry::CreatedDir {
                path: target.to_path_buf(),
            });
        }
        self.active = true;
        Ok(())
    }

    /// Persist the backup manifest if any changes were recorded.
    /// Returns `Some(backup_id)` if a backup was written, `None` if nothing changed.
    pub fn finish(mut self) -> Result<Option<String>> {
        self.flush_manifest()
    }

    fn flush_manifest(&mut self) -> Result<Option<String>> {
        if !self.active || self.manifest.entries.is_empty() {
            return Ok(None);
        }
        fs::create_dir_all(&self.backup_dir)?;
        let manifest_path = self.backup_dir.join(MANIFEST_NAME);
        let encoded = serde_json::to_vec_pretty(&self.manifest)
            .context("could not encode backup manifest")?;
        atomic_write(&manifest_path, &encoded)?;
        self.active = false;
        Ok(Some(self.manifest.id.clone()))
    }
}

impl Drop for BackupRecorder {
    fn drop(&mut self) {
        let _ = self.flush_manifest();
    }
}

#[derive(Debug, Clone)]
pub struct BackupSummary {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub entries: usize,
    pub path: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct UndoReport {
    pub backup_id: String,
    pub deleted_files: usize,
    pub deleted_dirs: usize,
    pub restored_files: usize,
    pub restored_dirs: usize,
}

pub fn list_backups(abacus_dir: &Path) -> Result<Vec<BackupSummary>> {
    let root = abacus_dir.join(BACKUPS_DIR_NAME);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join(MANIFEST_NAME);
        let Ok(raw) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<BackupManifest>(&raw) else {
            continue;
        };
        out.push(BackupSummary {
            id: manifest.id,
            created_at: manifest.created_at,
            entries: manifest.entries.len(),
            path: dir,
        });
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

pub fn undo_backup(
    abacus_dir: &Path,
    backup_id: Option<&str>,
    dry_run: bool,
) -> Result<UndoReport> {
    let backups = list_backups(abacus_dir)?;
    let chosen = match backup_id {
        Some(id) => backups
            .into_iter()
            .find(|b| b.id == id || b.id.starts_with(id))
            .with_context(|| format!("no backup matching `{id}` found"))?,
        None => backups
            .into_iter()
            .next()
            .context("no claude-bridge backups found to undo")?,
    };

    let manifest_path = chosen.path.join(MANIFEST_NAME);
    let raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("could not read {}", manifest_path.display()))?;
    let manifest: BackupManifest =
        serde_json::from_str(&raw).context("invalid backup manifest")?;
    if manifest.version != 1 {
        bail!("unsupported backup manifest version {}", manifest.version);
    }

    let mut report = UndoReport {
        backup_id: manifest.id.clone(),
        ..Default::default()
    };

    // Apply in reverse order so later writes are undone first.
    for entry in manifest.entries.iter().rev() {
        match entry {
            BackupEntry::CreatedFile { path } => {
                if path.exists() {
                    if !dry_run {
                        fs::remove_file(path).with_context(|| {
                            format!("could not remove {}", path.display())
                        })?;
                        // Clean up empty session workspace directory if applicable.
                        if let Some(parent) = path.parent() {
                            if parent != abacus_dir.join("sessions") {
                                let _ = fs::remove_dir(parent);
                            }
                        }
                    }
                    report.deleted_files += 1;
                }
            }
            BackupEntry::CreatedDir { path } => {
                if path.exists() {
                    if !dry_run {
                        fs::remove_dir_all(path).with_context(|| {
                            format!("could not remove {}", path.display())
                        })?;
                    }
                    report.deleted_dirs += 1;
                }
            }
            BackupEntry::OverwrittenFile { path, backup_rel } => {
                let src = chosen.path.join(backup_rel);
                if !src.is_file() {
                    bail!("missing backup file {}", src.display());
                }
                if !dry_run {
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let bytes = fs::read(&src)?;
                    atomic_write(path, &bytes)?;
                }
                report.restored_files += 1;
            }
            BackupEntry::OverwrittenDir { path, backup_rel } => {
                let src = chosen.path.join(backup_rel);
                if !src.is_dir() {
                    bail!("missing backup directory {}", src.display());
                }
                if !dry_run {
                    if path.exists() {
                        fs::remove_dir_all(path)?;
                    }
                    copy_dir_all(&src, path)?;
                }
                report.restored_dirs += 1;
            }
        }
    }

    if !dry_run {
        fs::remove_dir_all(&chosen.path).with_context(|| {
            format!("could not clean up backup dir {}", chosen.path.display())
        })?;
    }

    Ok(report)
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir_all(&s, &d)?;
        } else if s.is_file() {
            fs::copy(&s, &d)?;
        }
    }
    Ok(())
}
