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

## Quick start

Install [GitHub CLI](https://cli.github.com/) 2.81 or newer, then:

```bash
cargo build --release
./target/release/a2review
```

On first run, A2Review offers to open the GitHub browser login, then lets you
connect repositories for the active github.com account. Filter the list by
keyword; use the arrow keys to move, Space to mark each repository, and Enter
to save. You can also enter an `owner/repo` manually. Completing the selection
creates `~/.config/a2review/config.toml`; cancelling does not create a file.

A new repository uses **diff-only** context. Connecting a repository does not
start a reviewer, but an **already running daemon** can review its PRs on its
next poll. Before enabling private repositories, check which reviewer CLIs you
have enabled: a live review sends the selected PR content to the configured
reviewer and may post a comment. Choose **Dry-run Check** for a preview.

### Authentication and repository management

```bash
a2review auth status               # shows the active account; nonzero if not authenticated
a2review auth login                # browser login managed by gh
a2review auth logout               # changes gh login, not just A2Review
a2review repo list
a2review repo add                  # discovery, search and multi-select
a2review repo add owner/repo       # manual, no gh login required to edit config
a2review repo disable owner/repo
a2review repo enable owner/repo
a2review repo remove owner/repo
```

Use **Repository management (6)** to edit an existing repo's context. To
explicitly opt in to local checkout context when adding a repo, pass
`--context-mode worktree-readonly --local-path "/absolute/path/to/checkout"`.
Repository edits preserve unrelated TOML, including comments. Use
`--config PATH` to work with an alternative configuration. Authentication is
owned by `gh`, independent of that file; A2Review doesn't request, store or
display a GitHub token.

### Run modes

```bash
# 0. Interactive dashboard (q exits; actions return here)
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

Running `a2review` in a terminal opens the fullscreen dashboard. Use **1 Repos**
to toggle the selected repository with Enter or Space, **2 Stream** to browse
recent reviews and live output, and **3 Menu** to choose an action. Switching
tabs does not stop a stream. Use j/k or arrows to move, Ctrl-d/u for 12 lines,
g/G for the beginning/end, and the wheel to scroll. Click a tab or pane to
focus it; **m** releases the mouse for terminal text selection. Esc/s stops
the active stream and **q** restores your terminal. GitHub prompts and repository
management temporarily use the normal terminal, then return to the dashboard.

Use `a2review --plain` for the original line menu. Redirected streams, CI and
`TERM=dumb` also use that menu. `NO_COLOR` keeps the dashboard but disables
color and emphasis. `a2review --json` is shorthand for `status --json`.
Captured live streams use Unix process groups; elsewhere use the plain menu
for foreground reviews. The stream retains the latest 1,000 lines in memory.

Foreground watch reloads the config between polls. Disabling or removing a
repository applies to the next poll, not a review already underway. If the
config becomes missing or invalid, watch stops rather than reusing old settings.

In the macOS/Linux interactive dashboard, Ctrl+C stops foreground work or detaches the
background log stream; **detaching does not stop the daemon**. A hangup or
termination signal closes the application and its foreground subprocesses,
not the installed daemon. Choose
**Daemon Stop (5)** to stop and unregister it. Interrupting an in-progress
worktree review can leave its detached checkout in the cache until the next
review of that PR. A comment already delivered to GitHub is not undone. On other platforms,
foreground commands retain their standard console interrupt behavior.

## License

MIT
