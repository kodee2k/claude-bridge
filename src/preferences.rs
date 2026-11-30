use std::{
    collections::BTreeSet,
    fs,
    path::Path,
};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::{abacus::atomic_write, backup::BackupRecorder, claude::BridgePaths};

#[derive(Debug, Default, Clone)]
pub struct PreferencesImportReport {
    pub trusted_projects_added: usize,
    pub mcp_servers_added: usize,
    pub mcp_servers_skipped: usize,
    pub effort_level: Option<String>,
    pub effort_applied: bool,
    pub config_backed_up: bool,
}

pub fn import_preferences(
    paths: &BridgePaths,
    dry_run: bool,
    overwrite: bool,
    include_prefs: bool,
    include_mcp: bool,
    backup: Option<&mut BackupRecorder>,
) -> Result<PreferencesImportReport> {
    let mut report = PreferencesImportReport::default();

    let config_path = paths.abacus_dir.join("config.toml");
    let mut config: toml::Table = if config_path.is_file() {
        let raw = fs::read_to_string(&config_path)
            .with_context(|| format!("could not read {}", config_path.display()))?;
        raw.parse::<toml::Table>()
            .with_context(|| format!("invalid TOML in {}", config_path.display()))?
    } else {
        let mut t = toml::Table::new();
        t.insert("version".to_owned(), toml::Value::Integer(3));
        t
    };

    let claude_json_val: Option<Value> = fs::read_to_string(&paths.claude_json)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let settings_val: Option<Value> = fs::read_to_string(paths.claude_dir.join("settings.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let mut modified = false;

    if include_prefs {
        // 1. Trusted projects from ~/.claude.json -> [trust].projects
        if let Some(cj) = &claude_json_val {
            if let Some(projects) = cj.get("projects").and_then(Value::as_object) {
                let mut trusted: BTreeSet<String> = config
                    .get("trust")
                    .and_then(toml::Value::as_table)
                    .and_then(|t| t.get("projects"))
                    .and_then(toml::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(toml::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();

                let before = trusted.len();
                for (path_str, info) in projects {
                    if info
                        .get("hasTrustDialogAccepted")
                        .and_then(Value::as_bool)
                        == Some(true)
                        && Path::new(path_str).is_dir()
                    {
                        trusted.insert(path_str.clone());
                    }
                }
                let added = trusted.len().saturating_sub(before);
                if added > 0 {
                    report.trusted_projects_added = added;
                    let trust_table = ensure_table(&mut config, "trust");
                    trust_table.insert(
                        "projects".to_owned(),
                        toml::Value::Array(
                            trusted.into_iter().map(toml::Value::String).collect(),
                        ),
                    );
                    modified = true;
                }
            }
        }

        // 2. Effort level from ~/.claude/settings.json -> [profiles.<default_profile>].reasoning_effort
        if let Some(settings) = &settings_val {
            if let Some(effort) = settings.get("effortLevel").and_then(Value::as_str) {
                report.effort_level = Some(effort.to_owned());
                let mapped = match effort {
                    "low" | "medium" | "high" => Some(effort),
                    _ => None,
                };
                if let Some(effort_val) = mapped {
                    let default_profile = config
                        .get("default_profile")
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned);
                    if let Some(prof_name) = default_profile {
                        if let Some(profiles) =
                            config.get_mut("profiles").and_then(toml::Value::as_table_mut)
                        {
                            if let Some(prof) =
                                profiles.get_mut(&prof_name).and_then(toml::Value::as_table_mut)
                            {
                                if overwrite || !prof.contains_key("reasoning_effort") {
                                    prof.insert(
                                        "reasoning_effort".to_owned(),
                                        toml::Value::String(effort_val.to_owned()),
                                    );
                                    report.effort_applied = true;
                                    modified = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if include_mcp {
        if let Some(cj) = &claude_json_val {
            let mut mcp_sources: Vec<(&str, &Value)> = Vec::new();
            if let Some(global_mcp) = cj.get("mcpServers").and_then(Value::as_object) {
                for (name, cfg) in global_mcp {
                    mcp_sources.push((name.as_str(), cfg));
                }
            }
            if let Some(projects) = cj.get("projects").and_then(Value::as_object) {
                for proj_cfg in projects.values() {
                    if let Some(pmcp) = proj_cfg.get("mcpServers").and_then(Value::as_object) {
                        for (name, cfg) in pmcp {
                            mcp_sources.push((name.as_str(), cfg));
                        }
                    }
                }
            }

            if !mcp_sources.is_empty() {
                let mcp_table = ensure_table(&mut config, "mcp");
                for (name, cfg) in mcp_sources {
                    if mcp_table.contains_key(name) && !overwrite {
                        report.mcp_servers_skipped += 1;
                        continue;
                    }
                    if let Some(converted) = convert_mcp_server(cfg) {
                        mcp_table.insert(name.to_owned(), toml::Value::Table(converted));
                        report.mcp_servers_added += 1;
                        modified = true;
                    }
                }
            }
        }
    }

    if modified && !dry_run {
        if let Some(rec) = backup {
            rec.record_file_write(&config_path)?;
            report.config_backed_up = config_path.is_file();
        } else if config_path.is_file() {
            let backup_path = paths.abacus_dir.join("config.toml.claude-bridge.bak");
            if !backup_path.exists() {
                fs::copy(&config_path, &backup_path)?;
                report.config_backed_up = true;
            }
        }
        let encoded = toml::to_string_pretty(&config).context("could not encode config.toml")?;
        atomic_write(&config_path, encoded.as_bytes())?;
    }

    Ok(report)
}

fn ensure_table<'a>(root: &'a mut toml::Table, key: &str) -> &'a mut toml::Table {
    if !root.get(key).is_some_and(toml::Value::is_table) {
        root.insert(key.to_owned(), toml::Value::Table(toml::Table::new()));
    }
    root.get_mut(key)
        .and_then(toml::Value::as_table_mut)
        .expect("table just inserted")
}

fn convert_mcp_server(cfg: &Value) -> Option<toml::Table> {
    let mut t = toml::Table::new();
    let kind = cfg.get("type").and_then(Value::as_str).unwrap_or("");
    let url = cfg.get("url").and_then(Value::as_str);
    let command = cfg.get("command").and_then(Value::as_str);

    if kind == "http" || kind == "sse" || (command.is_none() && url.is_some()) {
        let url = url?;
        t.insert("transport".to_owned(), toml::Value::String("http".to_owned()));
        t.insert("url".to_owned(), toml::Value::String(url.to_owned()));
        if let Some(headers) = cfg.get("headers").and_then(Value::as_object) {
            let mut htable = toml::Table::new();
            for (k, v) in headers {
                if let Some(s) = v.as_str() {
                    htable.insert(k.clone(), toml::Value::String(s.to_owned()));
                }
            }
            if !htable.is_empty() {
                t.insert("headers".to_owned(), toml::Value::Table(htable));
            }
        }
    } else {
        let cmd = command?;
        t.insert("transport".to_owned(), toml::Value::String("stdio".to_owned()));
        t.insert("command".to_owned(), toml::Value::String(cmd.to_owned()));
        if let Some(args) = cfg.get("args").and_then(Value::as_array) {
            let arr: Vec<toml::Value> = args
                .iter()
                .filter_map(Value::as_str)
                .map(|s| toml::Value::String(s.to_owned()))
                .collect();
            t.insert("args".to_owned(), toml::Value::Array(arr));
        }
        if let Some(env) = cfg.get("env").and_then(Value::as_object) {
            let mut etable = toml::Table::new();
            for (k, v) in env {
                if let Some(s) = v.as_str() {
                    etable.insert(k.clone(), toml::Value::String(s.to_owned()));
                }
            }
            if !etable.is_empty() {
                t.insert("env".to_owned(), toml::Value::Table(etable));
            }
        }
    }
    t.insert("enabled".to_owned(), toml::Value::Boolean(true));
    Some(t)
}
