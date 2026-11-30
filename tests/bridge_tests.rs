use std::{fs, path::Path};

use serde_json::{Value, json};
use tempfile::tempdir;

#[test]
fn end_to_end_import_sessions_skills_memories_prefs_plans() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    let claude_json = dir.path().join(".claude.json");
    let abacus_dir = dir.path().join(".abacus");
    let workspace = dir.path().join("my-project");
    fs::create_dir_all(&workspace).unwrap();

    // 1. Setup ~/.abacus/config.toml with existing provider & profile
    fs::create_dir_all(&abacus_dir).unwrap();
    fs::write(
        abacus_dir.join("config.toml"),
        r#"version = 3
default_profile = "main"

[profiles.main]
model = "openrouter/claude-sonnet"
"#,
    )
    .unwrap();

    // 2. Setup ~/.claude.json with trusted project and MCP server
    let ws_str = workspace.to_string_lossy().into_owned();
    let cj = json!({
        "projects": {
            ws_str.clone(): {
                "hasTrustDialogAccepted": true
            }
        },
        "mcpServers": {
            "local-fs": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
                "env": { "LOG_LEVEL": "info" }
            }
        }
    });
    fs::write(&claude_json, serde_json::to_string_pretty(&cj).unwrap()).unwrap();

    // 3. Setup ~/.claude/settings.json
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("settings.json"),
        r#"{"effortLevel": "high"}"#,
    )
    .unwrap();

    // 4. Setup a Claude Code session JSONL with multi-line assistant message + tool_use + tool_result + custom-title
    let encoded_proj = workspace
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect::<String>();
    let proj_dir = claude_dir.join("projects").join(&encoded_proj);
    fs::create_dir_all(&proj_dir).unwrap();

    let sid = "11111111-2222-3333-4444-555555555555";
    let session_jsonl = proj_dir.join(format!("{sid}.jsonl"));
    let lines = vec![
        json!({
            "type": "user",
            "cwd": ws_str,
            "timestamp": "2026-10-19T20:00:00Z",
            "message": {"role": "user", "content": "Inspect Cargo.toml"}
        }),
        json!({
            "type": "assistant",
            "cwd": ws_str,
            "timestamp": "2026-10-19T20:00:05Z",
            "message": {
                "id": "msg_1",
                "model": "claude-sonnet-5-5",
                "role": "assistant",
                "content": [{"type": "thinking", "thinking": "Let me read it."}],
                "usage": {"input_tokens": 100, "output_tokens": 20}
            }
        }),
        json!({
            "type": "assistant",
            "cwd": ws_str,
            "timestamp": "2026-10-19T20:00:06Z",
            "message": {
                "id": "msg_1",
                "model": "claude-sonnet-5-5",
                "role": "assistant",
                "content": [{"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"path": "Cargo.toml"}}],
                "usage": {"input_tokens": 100, "output_tokens": 30}
            }
        }),
        json!({
            "type": "user",
            "cwd": ws_str,
            "timestamp": "2026-10-19T20:00:07Z",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "[package]\nname = \"demo\""}]
            }
        }),
        json!({
            "type": "assistant",
            "cwd": ws_str,
            "timestamp": "2026-10-19T20:00:10Z",
            "message": {
                "id": "msg_2",
                "model": "claude-sonnet-5-5",
                "role": "assistant",
                "content": [{"type": "text", "text": "The package is named demo."}]
            }
        }),
        json!({
            "type": "custom-title",
            "customTitle": "Inspect demo crate",
            "sessionId": sid
        }),
    ];
    let body = lines
        .into_iter()
        .map(|v| serde_json::to_string(&v).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&session_jsonl, body).unwrap();

    // 5. Setup a skill
    let skill_dir = claude_dir.join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: A test skill\n---\nDo things.\n",
    )
    .unwrap();
    fs::write(skill_dir.join("helper.py"), "print('hi')\n").unwrap();

    // 6. Setup a memory
    let mem_dir = proj_dir.join("memory");
    fs::create_dir_all(&mem_dir).unwrap();
    fs::write(mem_dir.join("MEMORY.md"), "Always run cargo test.").unwrap();

    // 7. Setup a plan
    let plans_dir = claude_dir.join("plans");
    fs::create_dir_all(&plans_dir).unwrap();
    fs::write(plans_dir.join("roadmap.md"), "# Roadmap\n- Step 1\n").unwrap();

    // Run the compiled binary against the temp directories
    let bin = env!("CARGO_BIN_EXE_claude-bridge");
    let status = std::process::Command::new(bin)
        .args([
            "--claude-dir",
            claude_dir.to_str().unwrap(),
            "--claude-json",
            claude_json.to_str().unwrap(),
            "--abacus-dir",
            abacus_dir.to_str().unwrap(),
            "import",
        ])
        .status()
        .unwrap();
    assert!(status.success());

    // Verify skill copied
    assert!(abacus_dir.join("skills/my-skill/SKILL.md").is_file());
    assert!(abacus_dir.join("skills/my-skill/helper.py").is_file());

    // Verify plan copied
    assert!(abacus_dir.join("plans/roadmap.md").is_file());

    // Verify memory imported
    let mem_raw = fs::read_to_string(abacus_dir.join("memories.json")).unwrap();
    let mem_val: Value = serde_json::from_str(&mem_raw).unwrap();
    assert_eq!(mem_val["version"], 2);
    assert_eq!(mem_val["memories"].as_array().unwrap().len(), 1);
    assert_eq!(mem_val["memories"][0]["body"], "Always run cargo test.");

    // Verify preferences & MCP merged while preserving profile
    let cfg_raw = fs::read_to_string(abacus_dir.join("config.toml")).unwrap();
    let cfg: toml::Table = cfg_raw.parse().unwrap();
    assert_eq!(
        cfg["profiles"]["main"]["reasoning_effort"].as_str(),
        Some("high")
    );
    assert_eq!(cfg["mcp"]["local-fs"]["command"].as_str(), Some("npx"));
    assert!(
        cfg["trust"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(ws_str.as_str()))
    );

    // Verify session imported & merged properly
    let sessions_root = abacus_dir.join("sessions");
    let mut found_session = None;
    for entry in fs::read_dir(&sessions_root).unwrap() {
        let p = entry.unwrap().path().join(format!("{sid}.json"));
        if p.is_file() {
            found_session = Some(p);
            break;
        }
    }
    let session_path = found_session.expect("imported session file should exist");
    let sess: Value = serde_json::from_str(&fs::read_to_string(&session_path).unwrap()).unwrap();
    assert_eq!(sess["version"], 3);
    assert_eq!(sess["title"], "Inspect demo crate");
    assert_eq!(sess["profile"], "main");
    let msgs = sess["messages"].as_array().unwrap();
    // system, user, assistant(merged thinking + tool_use), tool, assistant
    assert_eq!(msgs.len(), 5);
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(msgs[1]["role"], "user");
    assert_eq!(msgs[2]["role"], "assistant");
    assert_eq!(msgs[2]["tool_calls"].as_array().unwrap().len(), 1);
    assert_eq!(msgs[2]["reasoning_content"], "Let me read it.");
    assert_eq!(msgs[3]["role"], "tool");
    assert_eq!(msgs[3]["name"], "Read");
    assert_eq!(msgs[4]["role"], "assistant");
    assert_eq!(msgs[4]["content"], "The package is named demo.");

    // Verify idempotency on second run
    let out2 = std::process::Command::new(bin)
        .args([
            "--claude-dir",
            claude_dir.to_str().unwrap(),
            "--claude-json",
            claude_json.to_str().unwrap(),
            "--abacus-dir",
            abacus_dir.to_str().unwrap(),
            "import",
        ])
        .output()
        .unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stdout2.contains("0 imported, 1 already in Abacus"));
    assert!(Path::new(&abacus_dir.join("memories.json")).is_file());

    // Verify backup exists and `undo` reverts everything back to pre-import state
    let backups_out = std::process::Command::new(bin)
        .args([
            "--abacus-dir",
            abacus_dir.to_str().unwrap(),
            "backups",
        ])
        .output()
        .unwrap();
    assert!(backups_out.status.success());
    assert!(String::from_utf8_lossy(&backups_out.stdout).contains("Available backups"));

    let undo_out = std::process::Command::new(bin)
        .args([
            "--abacus-dir",
            abacus_dir.to_str().unwrap(),
            "undo",
        ])
        .output()
        .unwrap();
    assert!(undo_out.status.success());
    assert!(!session_path.exists(), "session should be removed by undo");
    assert!(!abacus_dir.join("skills/my-skill").exists(), "skill should be removed by undo");
    assert!(!abacus_dir.join("memories.json").exists(), "memories.json should be removed by undo");
    assert!(!abacus_dir.join("plans/roadmap.md").exists(), "plan should be removed by undo");

    let restored_cfg = fs::read_to_string(abacus_dir.join("config.toml")).unwrap();
    assert!(!restored_cfg.contains("reasoning_effort"));
    assert!(!restored_cfg.contains("local-fs"));
    assert!(restored_cfg.contains("default_profile = \"main\""));
}
