# OpenMix — Multi-Agent Swarm & Review Workflow

## Directory Isolation

```text
I:\OpenMix\                    # Workbench (NOT pushed to GitHub)
├── vmix26.0.0.45.exe          # Reference installer (stays outside repo)
├── _reference\                # Extracted reference tree (Room A only)
├── _analysis_raw\             # REA / Ghidra / ILSpy notes (Room A only)
├── _worktrees\                # Isolated git worktrees for parallel Room B workers
└── openmix\                   # 100% pure Rust Git + GitHub repository
```

## Role & Quota Distribution

1. **Commander / Orchestrator (Antigravity)**: Owns architecture, enforces the Room A / Room B firewall, reviews diffs, runs final verification gates, merges branches, and pushes to GitHub.
2. **Room A — Spec & Analysis Agents** (Gemini in Swarm + Codex/Claude with REA MCP):
   - Reads `_reference/` and public broadcast/API documentation.
   - Outputs clean functional specs to `openmix/docs/specs/<subsystem>.md`.
   - Never writes code inside `crates/` and never touches licensing/DRM.
3. **Room B — Rust Implementation Agents** (6.2 Sol & 6.2 Astra in Swarm + Codex CLI + Claude Code CLI in isolated worktrees):
   - Works strictly inside `openmix/` (or a dedicated worktree under `I:\OpenMix\_worktrees\<branch>`).
   - Reads only `docs/specs/` and `crates/`. Never reads `_reference/` or `_analysis_raw/`.
4. **Reviewer / QA Agents** (Cross-model review: e.g., code written by Sol reviewed by Astra/Claude/Codex):
   - Verifies clean-room compliance, tests, clippy/fmt, thread-safety, and spec alignment before merge into `main`.

## Merge & Quality Gate

Every branch merged into `main` must pass:
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
