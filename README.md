# A2Review

**Auto to Review & AI to Review** — Automated cross-model AI Agent PR code reviewer.

When an AI coding agent (`Claude Code`, `Codex`, `Gemini CLI`, `Antigravity`, etc.) opens a GitHub PR, `a2review` automatically dispatches a **different model family** to review the PR, posts a structured review comment, and provides a merge-gate `verify` command.

## Features

- **Model-family cross-verification**: Enforces cross-family review by model family (`claude` / `gpt` / `gemini` / custom), not just CLI binary name. Mixed-model PRs are routed to a 3rd family.
- **Built-in public CLI adapters + custom adapters**: Supports `claude`, `codex`, `gemini`, `agy`, and user-defined custom CLI command templates in `config.toml`.
- **Safe by default**:
  - `diff-only` context mode by default (no file/shell access); opt-in `worktree-readonly` per repo.
  - Fork/cross-repository PRs blocked by default.
  - GitHub tokens (`GITHUB_TOKEN`, `GH_TOKEN`) stripped from reviewer subprocesses.
  - Re-checks PR HEAD SHA right before posting to prevent stale approvals.
- **Flexible execution**:
  - One-shot: `a2review review <PR> --dry-run` / `a2review review <PR>`
  - Foreground terminal watch: `a2review watch` (runs only while terminal is open)
  - Background OS daemon: `a2review daemon install|uninstall|status` (macOS `launchd` / Linux `systemd --user`)
- **GUI/Web ready**: Separated into `a2review-core` (library crate) and `a2review-cli` with versioned JSON outputs (`--json`).

## Quick Start

```bash
cargo build --release
./target/release/a2review init --repo owner/repo
# Edit ~/.config/a2review/config.toml to enable your installed CLI reviewers
./target/release/a2review watch --once --dry-run
```

### Run modes

```bash
# 0. Interactive mode selector (choose foreground watch / background daemon / one-shot / dry-run)
a2review

# 1. Dry-run a single PR
a2review review 42 --dry-run

# 2. Foreground watch with live timestamped progress logs (stops on Ctrl+C)
a2review watch --interval 60

# 3. Background daemon (macOS launchd / Linux systemd --user)
a2review daemon install
a2review daemon status

# 4. Merge gate check
a2review verify 42
```

## License

MIT
