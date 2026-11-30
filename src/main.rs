mod abacus;
mod backup;
mod claude;
mod memories;
mod plans;
mod preferences;
mod sessions;
mod skills;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use crate::{
    backup::{BackupRecorder, list_backups, undo_backup},
    claude::BridgePaths,
    memories::import_memories,
    plans::import_plans,
    preferences::import_preferences,
    sessions::{SessionImportOptions, import_sessions},
    skills::import_skills,
};

#[derive(Parser, Debug)]
#[command(
    name = "claude-bridge",
    version,
    about = "Import Claude Code sessions, skills, memories, MCP servers, plans, and preferences into Abacus"
)]
struct Cli {
    /// Path to Claude Code state directory (default: ~/.claude)
    #[arg(long, global = true)]
    claude_dir: Option<PathBuf>,

    /// Path to Claude Code config file (default: ~/.claude.json)
    #[arg(long, global = true)]
    claude_json: Option<PathBuf>,

    /// Path to Abacus state directory (default: ~/.abacus)
    #[arg(long, global = true)]
    abacus_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Scan ~/.claude and report what can be imported into Abacus (makes no changes)
    Scan {
        /// Optional project workspace path filter
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Import Claude Code data into Abacus (creates a local undo backup by default)
    Import {
        /// Preview what would be imported without writing any files
        #[arg(long)]
        dry_run: bool,

        /// Overwrite existing sessions, skills, memories, or MCP entries in Abacus
        #[arg(long)]
        overwrite: bool,

        /// Skip creating a local undo backup before importing
        #[arg(long)]
        no_backup: bool,

        /// Categories to import (default: all)
        #[arg(long, value_enum, value_delimiter = ',')]
        only: Vec<Category>,

        /// Only import sessions/skills/memories for this project workspace path
        #[arg(long)]
        project: Option<PathBuf>,

        /// Abacus profile name to assign to imported sessions
        #[arg(long)]
        profile: Option<String>,

        /// Override model name for imported sessions
        #[arg(long)]
        model: Option<String>,

        /// Include sidechain/subagent messages inside session transcripts
        #[arg(long)]
        include_sidechains: bool,

        /// Limit the number of sessions processed (useful for testing)
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Undo a previous import using its local backup snapshot
    Undo {
        /// Backup ID (or prefix) to restore; defaults to the most recent backup
        #[arg(long)]
        backup: Option<String>,

        /// Preview what undo would restore/remove without modifying files
        #[arg(long)]
        dry_run: bool,
    },
    /// List available local import backups
    Backups,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum Category {
    Sessions,
    Skills,
    Memories,
    Preferences,
    Mcp,
    Plans,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = BridgePaths::discover(cli.claude_dir, cli.claude_json, cli.abacus_dir);

    match cli.command {
        Commands::Scan { project } => run_import(
            &paths,
            true,
            false,
            true,
            &[],
            project,
            None,
            None,
            false,
            None,
        ),
        Commands::Import {
            dry_run,
            overwrite,
            no_backup,
            only,
            project,
            profile,
            model,
            include_sidechains,
            limit,
        } => run_import(
            &paths,
            dry_run,
            overwrite,
            no_backup,
            &only,
            project,
            profile,
            model,
            include_sidechains,
            limit,
        ),
        Commands::Undo { backup, dry_run } => {
            let report = undo_backup(&paths.abacus_dir, backup.as_deref(), dry_run)?;
            println!(
                "claude-bridge undo ({}) [backup {}]\n  files deleted:  {}\n  dirs deleted:   {}\n  files restored: {}\n  dirs restored:  {}",
                if dry_run { "dry-run" } else { "applied" },
                report.backup_id,
                report.deleted_files,
                report.deleted_dirs,
                report.restored_files,
                report.restored_dirs,
            );
            Ok(())
        }
        Commands::Backups => {
            let backups = list_backups(&paths.abacus_dir)?;
            if backups.is_empty() {
                println!(
                    "No backups found in {}",
                    paths.abacus_dir.join(backup::BACKUPS_DIR_NAME).display()
                );
            } else {
                println!("Available backups (newest first):");
                for b in backups {
                    println!(
                        "  {}  ({} entries, {})",
                        b.id,
                        b.entries,
                        b.created_at.format("%Y-%m-%d %H:%M:%S UTC")
                    );
                }
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_import(
    paths: &BridgePaths,
    dry_run: bool,
    overwrite: bool,
    no_backup: bool,
    only: &[Category],
    project: Option<PathBuf>,
    profile: Option<String>,
    model: Option<String>,
    include_sidechains: bool,
    limit: Option<usize>,
) -> Result<()> {
    let all = only.is_empty();
    let has = |cat: Category| all || only.contains(&cat);

    let mut recorder = (!dry_run && !no_backup).then(|| BackupRecorder::new(&paths.abacus_dir));

    println!(
        "claude-bridge ({})\n  claude dir:  {}\n  claude json: {}\n  abacus dir:  {}\n",
        if dry_run { "dry-run / scan" } else { "import" },
        paths.claude_dir.display(),
        paths.claude_json.display(),
        paths.abacus_dir.display(),
    );

    if has(Category::Sessions) {
        let report = import_sessions(
            paths,
            &SessionImportOptions {
                dry_run,
                overwrite,
                include_sidechains,
                project_filter: project.clone(),
                profile_override: profile,
                model_override: model,
                limit,
            },
            recorder.as_mut(),
        )?;
        println!(
            "Sessions: {} found across {} projects -> {} {}, {} already in Abacus, {} empty/skipped ({} messages)",
            report.found,
            report.projects,
            report.imported,
            if dry_run { "to import" } else { "imported" },
            report.skipped_existing,
            report.skipped_empty,
            report.total_messages,
        );
        for err in &report.failed {
            eprintln!("  [warn] {err}");
        }
    }

    if has(Category::Skills) {
        let report = import_skills(
            paths,
            dry_run,
            overwrite,
            project.as_deref(),
            recorder.as_mut(),
        )?;
        println!(
            "Skills:   {} found -> {} {}, {} already in Abacus, {} invalid",
            report.found,
            report.imported,
            if dry_run { "to import" } else { "imported" },
            report.skipped_existing,
            report.invalid,
        );
        if !report.names.is_empty() {
            println!("          {}", report.names.join(", "));
        }
    }

    if has(Category::Memories) {
        let report = import_memories(
            paths,
            dry_run,
            overwrite,
            project.as_deref(),
            recorder.as_mut(),
        )?;
        println!(
            "Memories: {} files found -> {} entries {}, {} already in Abacus, {} empty",
            report.files_found,
            report.imported,
            if dry_run { "to import" } else { "imported" },
            report.skipped_existing,
            report.skipped_empty,
        );
    }

    if has(Category::Preferences) || has(Category::Mcp) {
        let report = import_preferences(
            paths,
            dry_run,
            overwrite,
            has(Category::Preferences),
            has(Category::Mcp),
            recorder.as_mut(),
        )?;
        if has(Category::Preferences) {
            println!(
                "Prefs:    {} trusted projects {}, effort_level={}{}",
                report.trusted_projects_added,
                if dry_run { "to add" } else { "added" },
                report.effort_level.as_deref().unwrap_or("none"),
                if report.effort_applied {
                    " (applied to default profile)"
                } else {
                    ""
                },
            );
        }
        if has(Category::Mcp) {
            println!(
                "MCP:      {} servers {}, {} already configured",
                report.mcp_servers_added,
                if dry_run { "to add" } else { "added" },
                report.mcp_servers_skipped,
            );
        }
    }

    if has(Category::Plans) && project.is_none() {
        let report = import_plans(paths, dry_run, overwrite, recorder.as_mut())?;
        println!(
            "Plans:    {} found -> {} {}, {} already in Abacus",
            report.found,
            report.imported,
            if dry_run { "to import" } else { "imported" },
            report.skipped_existing,
        );
    }

    if let Some(rec) = recorder {
        let count = rec.entry_count();
        let backup_dir = rec.backup_dir().to_path_buf();
        if let Some(id) = rec.finish()? {
            println!(
                "\nBackup:   saved {} ({} entries) at {}\n          Run `claude-bridge undo` to revert this import.",
                id,
                count,
                backup_dir.display()
            );
        }
    }

    Ok(())
}
