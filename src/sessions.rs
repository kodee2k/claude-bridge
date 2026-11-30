use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    abacus::{
        AbacusSession, SESSION_VERSION, atomic_write, read_default_profile, repair_messages,
        title_from_prompt, workspace_key,
    },
    backup::BackupRecorder,
    claude::{BridgePaths, fallback_decode_project_dir, load_project_path_map},
};

#[derive(Debug, Default, Clone)]
pub struct SessionImportReport {
    pub found: usize,
    pub imported: usize,
    pub skipped_existing: usize,
    pub skipped_empty: usize,
    pub failed: Vec<String>,
    pub total_messages: usize,
    pub projects: usize,
}

#[derive(Debug, Clone)]
pub struct SessionImportOptions {
    pub dry_run: bool,
    pub overwrite: bool,
    pub include_sidechains: bool,
    pub project_filter: Option<PathBuf>,
    pub profile_override: Option<String>,
    pub model_override: Option<String>,
    pub limit: Option<usize>,
}

/// Accumulated state for a single assistant `message.id` across multiple JSONL lines.
#[derive(Default)]
struct PendingAssistant {
    text_parts: Vec<String>,
    thinking_parts: Vec<String>,
    tool_calls: Vec<Value>,
}

impl PendingAssistant {
    fn is_empty(&self) -> bool {
        self.text_parts.is_empty() && self.thinking_parts.is_empty() && self.tool_calls.is_empty()
    }

    fn into_message(self) -> Value {
        let content = if self.text_parts.is_empty() {
            Value::Null
        } else {
            Value::String(self.text_parts.join("\n"))
        };
        let mut msg = json!({
            "role": "assistant",
            "content": content,
        });
        if !self.thinking_parts.is_empty() {
            msg["reasoning_content"] = Value::String(self.thinking_parts.join("\n"));
        }
        if !self.tool_calls.is_empty() {
            msg["tool_calls"] = Value::Array(self.tool_calls);
        }
        msg
    }
}

pub fn import_sessions(
    paths: &BridgePaths,
    opts: &SessionImportOptions,
    mut backup: Option<&mut BackupRecorder>,
) -> Result<SessionImportReport> {
    let mut report = SessionImportReport::default();
    let projects_dir = paths.claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return Ok(report);
    }

    let project_map = load_project_path_map(&paths.claude_json);
    let (default_profile, default_model) = read_default_profile(&paths.abacus_dir);
    let target_profile = opts.profile_override.clone().unwrap_or(default_profile);

    let mut project_dirs: Vec<PathBuf> = fs::read_dir(&projects_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    project_dirs.sort();
    report.projects = project_dirs.len();

    'outer: for proj_dir in project_dirs {
        let encoded_name = proj_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();

        let mut jsonl_files: Vec<PathBuf> = match fs::read_dir(&proj_dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
                .collect(),
            Err(_) => continue,
        };
        jsonl_files.sort();

        for jsonl_path in jsonl_files {
            if let Some(limit) = opts.limit {
                if report.found >= limit {
                    break 'outer;
                }
            }
            report.found += 1;

            let stem = jsonl_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session");
            let session_id = Uuid::parse_str(stem).unwrap_or_else(|_| {
                let mut h1 = 0xcbf29ce484222325_u64;
                let mut h2 = 0xaf63bd4c8601b7df_u64;
                for &b in stem.as_bytes() {
                    h1 = (h1 ^ u64::from(b)).wrapping_mul(0x100000001b3);
                    h2 = (h2 ^ u64::from(b)).wrapping_mul(0x100000001b3);
                }
                Uuid::from_u128((u128::from(h1) << 64) | u128::from(h2))
            });

            match parse_claude_session(
                &jsonl_path,
                &proj_dir,
                &encoded_name,
                session_id,
                &project_map,
                opts.include_sidechains,
            ) {
                Ok(None) => {
                    report.skipped_empty += 1;
                }
                Ok(Some(parsed)) => {
                    if let Some(filter) = &opts.project_filter {
                        if &parsed.workspace != filter {
                            continue;
                        }
                    }

                    let out_dir = paths
                        .abacus_dir
                        .join("sessions")
                        .join(workspace_key(&parsed.workspace));
                    let out_path = out_dir.join(format!("{session_id}.json"));

                    if out_path.exists() && !opts.overwrite {
                        report.skipped_existing += 1;
                        continue;
                    }

                    let model = opts
                        .model_override
                        .clone()
                        .or(parsed.model)
                        .or_else(|| default_model.clone())
                        .unwrap_or_else(|| "claude-sonnet".to_owned());

                    let msg_count = parsed.messages.len().saturating_sub(1);
                    let session = AbacusSession {
                        version: SESSION_VERSION,
                        id: session_id,
                        workspace: parsed.workspace,
                        title: parsed.title,
                        profile: target_profile.clone(),
                        model,
                        created_at: parsed.created_at,
                        updated_at: parsed.updated_at,
                        messages: parsed.messages,
                        goal: None,
                        tasks: Vec::new(),
                        compaction: None,
                        tokens_used: parsed.tokens_used,
                        active_secs: parsed.active_secs,
                        forked_from: None,
                    };

                    if !opts.dry_run {
                        if let Some(rec) = backup.as_deref_mut() {
                            rec.record_file_write(&out_path)?;
                        }
                        let encoded = serde_json::to_vec(&session)
                            .context("could not encode abacus session")?;
                        atomic_write(&out_path, &encoded)?;
                    }
                    report.imported += 1;
                    report.total_messages += msg_count;
                }
                Err(err) => {
                    report
                        .failed
                        .push(format!("{}: {err:#}", jsonl_path.display()));
                }
            }
        }
    }

    Ok(report)
}

struct ParsedSession {
    workspace: PathBuf,
    title: String,
    model: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    messages: Vec<Value>,
    tokens_used: u64,
    active_secs: u64,
}

fn parse_claude_session(
    jsonl_path: &Path,
    proj_dir: &Path,
    encoded_name: &str,
    session_id: Uuid,
    project_map: &HashMap<String, PathBuf>,
    include_sidechains: bool,
) -> Result<Option<ParsedSession>> {
    let file = File::open(jsonl_path)
        .with_context(|| format!("could not open {}", jsonl_path.display()))?;
    let reader = BufReader::new(file);

    let mut cwd: Option<PathBuf> = None;
    let mut custom_title: Option<String> = read_sidecar_title(proj_dir, jsonl_path);
    let mut last_prompt: Option<String> = None;
    let mut first_user_prompt: Option<String> = None;
    let mut last_model: Option<String> = None;
    let mut min_ts: Option<DateTime<Utc>> = None;
    let mut max_ts: Option<DateTime<Utc>> = None;
    let mut cost_state_tokens: Option<u64> = None;
    let mut cost_state_secs: Option<u64> = None;
    let mut summed_tokens: u64 = 0;

    let mut messages: Vec<Value> = Vec::new();
    let mut pending_id: Option<String> = None;
    let mut pending_assistant = PendingAssistant::default();
    let mut tool_names: HashMap<String, String> = HashMap::new();

    let flush_pending =
        |pending_id: &mut Option<String>,
         pending: &mut PendingAssistant,
         messages: &mut Vec<Value>| {
            if !pending.is_empty() {
                messages.push(std::mem::take(pending).into_message());
            }
            *pending_id = None;
        };

    for line_res in reader.lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        let event_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(
            event_type,
            "api-request"
                | "api-request-blob"
                | "api-request-shape"
                | "file-history-snapshot"
                | "file-history-delta"
                | "queue-operation"
                | "atis-latch"
                | "tools-used"
                | "mode"
                | "attachment"
        ) {
            continue;
        }

        if !include_sidechains && entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        if let Some(ts_str) = entry.get("timestamp").and_then(Value::as_str) {
            if let Ok(ts) = DateTime::parse_from_rfc3339(ts_str) {
                let utc = ts.with_timezone(&Utc);
                min_ts = Some(min_ts.map_or(utc, |m| m.min(utc)));
                max_ts = Some(max_ts.map_or(utc, |m| m.max(utc)));
            }
        }

        if cwd.is_none() {
            if let Some(c) = entry.get("cwd").and_then(Value::as_str) {
                if !c.is_empty() {
                    cwd = Some(PathBuf::from(c));
                }
            }
        }

        match event_type {
            "custom-title" => {
                if let Some(t) = entry.get("customTitle").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        custom_title = Some(t.trim().to_owned());
                    }
                }
            }
            "last-prompt" => {
                if let Some(p) = entry.get("lastPrompt").and_then(Value::as_str) {
                    if !p.trim().is_empty() {
                        last_prompt = Some(p.trim().to_owned());
                    }
                }
            }
            "cost-state" => {
                if let Some(ms) = entry.get("totalDuration").and_then(Value::as_u64) {
                    cost_state_secs = Some(ms / 1000);
                }
                if let Some(mu) = entry.get("modelUsage").and_then(Value::as_object) {
                    let mut total = 0_u64;
                    for stats in mu.values() {
                        total += stats.get("inputTokens").and_then(Value::as_u64).unwrap_or(0);
                        total += stats.get("outputTokens").and_then(Value::as_u64).unwrap_or(0);
                        total += stats
                            .get("cacheReadInputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        total += stats
                            .get("cacheCreationInputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                    }
                    if total > 0 {
                        cost_state_tokens = Some(total);
                    }
                }
            }
            "assistant" => {
                let Some(msg) = entry.get("message") else {
                    continue;
                };
                if let Some(m) = msg.get("model").and_then(Value::as_str) {
                    if !m.is_empty() {
                        last_model = Some(m.to_owned());
                    }
                }
                if let Some(usage) = msg.get("usage") {
                    summed_tokens += usage
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    summed_tokens += usage
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    summed_tokens += usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    summed_tokens += usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                }

                let msg_id = msg
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if msg_id.is_some() && msg_id != pending_id {
                    flush_pending(&mut pending_id, &mut pending_assistant, &mut messages);
                    pending_id = msg_id;
                } else if msg_id.is_none() && pending_id.is_some() {
                    flush_pending(&mut pending_id, &mut pending_assistant, &mut messages);
                }

                append_assistant_content(msg.get("content"), &mut pending_assistant, &mut tool_names);
            }
            "user" => {
                flush_pending(&mut pending_id, &mut pending_assistant, &mut messages);
                let Some(msg) = entry.get("message") else {
                    continue;
                };
                let converted = convert_user_content(msg.get("content"), &tool_names);
                for out in converted {
                    if first_user_prompt.is_none()
                        && out.get("role").and_then(Value::as_str) == Some("user")
                    {
                        let txt = extract_message_text(&out);
                        if !txt.trim().is_empty() {
                            first_user_prompt = Some(txt);
                        }
                    }
                    messages.push(out);
                }
            }
            _ => {}
        }
    }

    flush_pending(&mut pending_id, &mut pending_assistant, &mut messages);

    if messages.is_empty() {
        return Ok(None);
    }

    let workspace = cwd
        .or_else(|| project_map.get(encoded_name).cloned())
        .unwrap_or_else(|| fallback_decode_project_dir(encoded_name));

    let system_msg = json!({
        "role": "system",
        "content": format!(
            "Imported from Claude Code session {} (workspace: {}).",
            session_id,
            workspace.display()
        ),
    });
    messages.insert(0, system_msg);
    repair_messages(&mut messages);

    let now = Utc::now();
    let created_at = min_ts.unwrap_or(now);
    let updated_at = max_ts.unwrap_or(created_at);
    let active_secs = cost_state_secs.unwrap_or_else(|| {
        let secs = (updated_at - created_at).num_seconds();
        u64::try_from(secs.max(0)).unwrap_or(0)
    });
    let tokens_used = cost_state_tokens.unwrap_or(summed_tokens);

    let title = custom_title
        .or_else(|| first_user_prompt.as_deref().map(title_from_prompt))
        .or_else(|| last_prompt.as_deref().map(title_from_prompt))
        .unwrap_or_else(|| "Imported Claude session".to_owned());

    Ok(Some(ParsedSession {
        workspace,
        title,
        model: last_model,
        created_at,
        updated_at,
        messages,
        tokens_used,
        active_secs,
    }))
}

fn read_sidecar_title(proj_dir: &Path, jsonl_path: &Path) -> Option<String> {
    let stem = jsonl_path.file_stem()?.to_str()?;
    let title_file = proj_dir.join(stem).join("custom-title.json");
    let raw = fs::read_to_string(title_file).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("customTitle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn append_assistant_content(
    content: Option<&Value>,
    pending: &mut PendingAssistant,
    tool_names: &mut HashMap<String, String>,
) {
    let Some(content) = content else {
        return;
    };
    if let Some(s) = content.as_str() {
        if !s.is_empty() {
            pending.text_parts.push(s.to_owned());
        }
        return;
    }
    let Some(blocks) = content.as_array() else {
        return;
    };
    for block in blocks {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        match btype {
            "text" => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    if !t.is_empty() {
                        pending.text_parts.push(t.to_owned());
                    }
                }
            }
            "thinking" => {
                if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                    if !t.is_empty() {
                        pending.thinking_parts.push(t.to_owned());
                    }
                }
            }
            "tool_use" => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                let args = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_owned());
                if !id.is_empty() {
                    tool_names.insert(id.clone(), name.clone());
                }
                pending.tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": args,
                    }
                }));
            }
            _ => {}
        }
    }
}

fn convert_user_content(
    content: Option<&Value>,
    tool_names: &HashMap<String, String>,
) -> Vec<Value> {
    let Some(content) = content else {
        return Vec::new();
    };
    if let Some(s) = content.as_str() {
        if s.trim().is_empty() {
            return Vec::new();
        }
        return vec![json!({
            "role": "user",
            "content": s,
        })];
    }
    let Some(blocks) = content.as_array() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut user_parts: Vec<Value> = Vec::new();
    let mut all_text_only = true;

    for block in blocks {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        match btype {
            "tool_result" => {
                let id = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let result_text = extract_tool_result_text(block.get("content"));
                let mut msg = json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": result_text,
                });
                if let Some(name) = tool_names.get(id) {
                    msg["name"] = Value::String(name.clone());
                }
                out.push(msg);
            }
            "text" => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    if !t.is_empty() {
                        user_parts.push(json!({"type": "text", "text": t}));
                    }
                }
            }
            "image" => {
                if let Some(source) = block.get("source") {
                    if source.get("type").and_then(Value::as_str) == Some("base64") {
                        let media = source
                            .get("media_type")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        if let Some(data) = source.get("data").and_then(Value::as_str) {
                            all_text_only = false;
                            user_parts.push(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{media};base64,{data}")
                                }
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !user_parts.is_empty() {
        if all_text_only {
            let joined = user_parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.trim().is_empty() {
                out.push(json!({
                    "role": "user",
                    "content": joined,
                }));
            }
        } else {
            out.push(json!({
                "role": "user",
                "content": user_parts,
            }));
        }
    }

    out
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = content.as_array() {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|b| {
                if let Some(s) = b.as_str() {
                    return Some(s.to_owned());
                }
                b.get("text").and_then(Value::as_str).map(str::to_owned)
            })
            .collect();
        return parts.join("\n");
    }
    content.to_string()
}

fn extract_message_text(msg: &Value) -> String {
    match msg.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
