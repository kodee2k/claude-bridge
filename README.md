# claude-bridge

A fast, standalone Rust CLI that migrates your **Claude Code** (`~/.claude` and `~/.claude.json`) data into **Abacus** (`~/.abacus`), so you can resume your existing projects and sessions in Abacus without losing context.

## What it imports

| Category | Source (Claude Code) | Target (Abacus) |
| --- | --- | --- |
| **Sessions & History** | `~/.claude/projects/*/*.jsonl` | `~/.abacus/sessions/<workspace-key>/<uuid>.json` (v3) |
| **Skills** | `~/.claude/skills/*` and `<project>/.claude/skills/*` | `~/.abacus/skills/*` and `<project>/.abacus/skills/*` |
| **Memories** | `~/.claude/projects/*/memory/*.md` | `~/.abacus/memories.json` (v2) |
| **Preferences** | `~/.claude/settings.json` (`effortLevel`), `~/.claude.json` (`hasTrustDialogAccepted`) | `~/.abacus/config.toml` (`[trust]`, `reasoning_effort`) |
| **MCP Servers** | `~/.claude.json` (`mcpServers`, per-project `mcpServers`) | `~/.abacus/config.toml` (`[mcp.<name>]`) |
| **Plans** | `~/.claude/plans/*.md` | `~/.abacus/plans/*.md` |

### Key details
- **Idempotent by default**: Already-imported sessions, skills, memories, and MCP servers are skipped unless `--overwrite` is passed.
- **Safe config updates**: Existing providers, profiles, and settings in `~/.abacus/config.toml` are preserved, and a backup (`config.toml.claude-bridge.bak`) is created before any edit.
- **Transcript repair**: Multi-line assistant blocks sharing a `message.id` are merged, `tool_use` / `tool_result` pairs are converted to Abacus's OpenAI-compatible format, and orphan tool calls/results are repaired so resumed sessions work with strict providers.
- **Streaming parser**: Reads large `.jsonl` session transcripts line-by-line with low memory overhead.

## Installation

Build from source with Cargo (Rust 1.88+ / edition 2024):

```bash
cargo build --release
```

Or install directly onto your `PATH`:

```bash
cargo install --path .
```

## Usage

### 1. Preview what will be imported (read-only)

```bash
claude-bridge scan
```

### 2. Run the full import

```bash
claude-bridge import
```

### 3. Selective or custom imports

```bash
# Dry-run without writing any files
claude-bridge import --dry-run

# Import only specific categories
claude-bridge import --only sessions,skills,memories

# Import only for a single workspace
claude-bridge import --project /path/to/repo

# Override the target Abacus profile or model for imported sessions
claude-bridge import --profile main --model openrouter/claude-sonnet

# Overwrite previously imported items
claude-bridge import --overwrite
```

### 4. Backup & Undo

Every `claude-bridge import` automatically saves a local snapshot under `~/.abacus/.claude-bridge-backups/<backup-id>/` before writing or modifying any files (skip with `--no-backup`).

```bash
# List available local backups
claude-bridge backups

# Preview what undo would revert
claude-bridge undo --dry-run

# Revert the most recent import (deletes newly added files/dirs and restores overwritten ones)
claude-bridge undo

# Revert a specific backup by ID or prefix
claude-bridge undo --backup 20261130-144139
```

### Global options

- `--claude-dir <PATH>`: Override `~/.claude`
- `--claude-json <PATH>`: Override `~/.claude.json`
- `--abacus-dir <PATH>`: Override `~/.abacus`

## Development

Run the test suite:

```bash
cargo test
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
