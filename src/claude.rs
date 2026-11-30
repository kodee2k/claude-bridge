use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

/// Resolved paths for Claude Code and Abacus data directories.
#[derive(Debug, Clone)]
pub struct BridgePaths {
    pub claude_dir: PathBuf,
    pub claude_json: PathBuf,
    pub abacus_dir: PathBuf,
}

impl BridgePaths {
    pub fn discover(
        claude_dir: Option<PathBuf>,
        claude_json: Option<PathBuf>,
        abacus_dir: Option<PathBuf>,
    ) -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            claude_dir: claude_dir.unwrap_or_else(|| home.join(".claude")),
            claude_json: claude_json.unwrap_or_else(|| home.join(".claude.json")),
            abacus_dir: abacus_dir.unwrap_or_else(|| home.join(".abacus")),
        }
    }
}

/// Encode a filesystem path the way Claude Code encodes project directory names under `~/.claude/projects/`.
pub fn encode_claude_project_key(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Build a lookup map from Claude Code's encoded project directory name -> real project PathBuf
/// using the `projects` keys in `~/.claude.json`.
pub fn load_project_path_map(claude_json: &Path) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    let Ok(raw) = fs::read_to_string(claude_json) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return map;
    };
    let Some(projects) = val.get("projects").and_then(Value::as_object) else {
        return map;
    };
    for key in projects.keys() {
        let path = PathBuf::from(key);
        map.insert(encode_claude_project_key(&path), path);
    }
    map
}

/// Best-effort fallback to decode `-home-op-foo` when neither `cwd` nor `.claude.json` has it.
pub fn fallback_decode_project_dir(encoded: &str) -> PathBuf {
    if let Some(rest) = encoded.strip_prefix('-') {
        PathBuf::from(format!("/{}", rest.replace('-', "/")))
    } else {
        PathBuf::from(encoded)
    }
}
