use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub const SESSION_VERSION: u32 = 3;
pub const MEMORY_FILE_VERSION: u32 = 2;

/// Abacus session file schema (version 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbacusSession {
    pub version: u32,
    pub id: Uuid,
    pub workspace: PathBuf,
    pub title: String,
    pub profile: String,
    pub model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub messages: Vec<Value>,
    pub goal: Option<Value>,
    #[serde(default)]
    pub tasks: Vec<Value>,
    pub compaction: Option<Value>,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub active_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<Uuid>,
}

/// Abacus memory entry (`~/.abacus/memories.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbacusMemory {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub workspace: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbacusMemoryFile {
    pub version: u32,
    pub memories: Vec<AbacusMemory>,
}

impl Default for AbacusMemoryFile {
    fn default() -> Self {
        Self {
            version: MEMORY_FILE_VERSION,
            memories: Vec::new(),
        }
    }
}

/// Exact FNV-1a workspace key used by `abacus/src/session.rs`.
pub fn workspace_key(workspace: &Path) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in workspace.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let name = workspace
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("workspace")
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect::<String>();
    format!("{name}-{hash:016x}")
}

/// Write bytes atomically via a temporary file in the same directory.
pub fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create directory {}", parent.display()))?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    if let Err(err) = fs::write(&tmp_path, content) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("could not write {}", tmp_path.display()));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!("could not rename {} to {}", tmp_path.display(), path.display())
        });
    }
    Ok(())
}

/// Clip a prompt to a short title (matching Abacus's 72-char title convention).
pub fn title_from_prompt(prompt: &str) -> String {
    let squeezed: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut clipped: String = squeezed.chars().take(71).collect();
    if squeezed.chars().count() > 71 {
        clipped.push('…');
    }
    if clipped.is_empty() {
        "Imported Claude session".to_owned()
    } else {
        clipped
    }
}

/// Read `default_profile` (and its `model`, if set) from `~/.abacus/config.toml`.
pub fn read_default_profile(abacus_dir: &Path) -> (String, Option<String>) {
    let config_path = abacus_dir.join("config.toml");
    let Ok(raw) = fs::read_to_string(&config_path) else {
        return ("default".to_owned(), None);
    };
    let Ok(table) = raw.parse::<toml::Table>() else {
        return ("default".to_owned(), None);
    };
    let profile = table
        .get("default_profile")
        .and_then(toml::Value::as_str)
        .unwrap_or("default")
        .to_owned();
    let model = table
        .get("profiles")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get(&profile))
        .and_then(toml::Value::as_table)
        .and_then(|p| p.get("model"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    (profile, model)
}

/// Repair tool_call / tool_result pairing so strict providers accept the imported transcript.
/// Mirrors `abacus/src/session.rs::repair_messages`.
pub fn repair_messages(messages: &mut Vec<Value>) {
    // Pass 1: drop tool_calls with invalid JSON arguments.
    for message in messages.iter_mut() {
        let (dropped, now_empty) = {
            let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) else {
                continue;
            };
            let before = calls.len();
            calls.retain(|call| {
                call.pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .is_some_and(|args| serde_json::from_str::<Value>(args).is_ok())
            });
            (before - calls.len(), calls.is_empty())
        };
        if dropped > 0 && now_empty {
            if let Some(obj) = message.as_object_mut() {
                obj.remove("tool_calls");
            }
        }
    }

    // Pass 2: insert synthetic tool results for any unanswered tool_call.
    let answered: HashSet<String> = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        .filter_map(|m| m.get("tool_call_id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();

    let mut idx = 0;
    while idx < messages.len() {
        let orphan_ids: Vec<(String, Option<String>)> = messages[idx]
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|calls| {
                calls
                    .iter()
                    .filter_map(|call| {
                        let id = call.get("id").and_then(Value::as_str)?;
                        if answered.contains(id) {
                            return None;
                        }
                        let name = call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        Some((id.to_owned(), name))
                    })
                    .collect()
            })
            .unwrap_or_default();

        for (offset, (id, name)) in orphan_ids.iter().enumerate() {
            let mut msg = json!({
                "role": "tool",
                "tool_call_id": id,
                "content": "Error: tool result was not recorded in the original Claude Code session.",
            });
            if let Some(n) = name {
                msg["name"] = Value::String(n.clone());
            }
            messages.insert(idx + 1 + offset, msg);
        }
        idx += 1 + orphan_ids.len();
    }

    // Pass 3: drop orphan tool results whose tool_call_id is not present.
    let known_calls: HashSet<String> = messages
        .iter()
        .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
        .flatten()
        .filter_map(|call| call.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();

    messages.retain(|m| {
        if m.get("role").and_then(Value::as_str) != Some("tool") {
            return true;
        }
        m.get("tool_call_id")
            .and_then(Value::as_str)
            .is_some_and(|id| known_calls.contains(id))
    });
}
