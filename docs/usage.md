# Usage and dashboard

[English](usage.md) | [한국어](usage.ko.md) | [README](../README.md)

## 1. Prerequisites & Build

- [GitHub CLI (`gh`)](https://cli.github.com/) **2.81+**
- Recent stable Rust toolchain (Edition 2024); macOS or Linux for live reviews
- For a live review, a trusted, working reviewer CLI for a family other than the tagged implementer (e.g., `claude`, `codex`, `gemini`, `agy`, or a custom CLI). The implementer's CLI need not be installed on the review host.

```bash
git clone https://github.com/Dobbymin/a2-review.git
cd a2-review
cargo build --release --locked
./target/release/a2review
```

Optionally install the binary into your `PATH`:

```bash
cargo install --locked --path crates/a2review-cli
# Confirm a2review is on PATH:
a2review --help
```

## 2. First Run & Interactive TUI Dashboard

Running `a2review` in an interactive terminal launches the fullscreen dashboard:

- On first run, A2Review offers to open the GitHub browser login (`gh`) and lets you select repositories for the active `github.com` account. Filter by keyword, move with arrow keys, mark with `Space`, and save with `Enter` (or enter `owner/repo` manually).
- Saving creates `~/.config/a2review/config.toml`; cancelling repository selection does not create this config.
- Newly added repositories default to **`diff-only`** context. Connecting a repository does not start a reviewer immediately, but an **already running daemon** will pick up its PRs on the next poll. Before enabling private repositories, verify which reviewer CLIs are enabled and preview a PR with `Enter`, then `p`.

### PR board

The first screen groups the open PRs of your enabled repositories by state. The reason and recent history of the selected PR appear on the right. Dashboard text is in Korean.

| Group | PRs |
| --- | --- |
| **! 조치 필요** (needs action) | Changes requested, failed review or check, needs a human, implementation model not declared, and similar |
| **~ 진행 중** (running) | Being reviewed now |
| **· 대기** (waiting) | Current commit not reviewed yet |
| **✓ 완료** (done) | Current commit passed a cross-model review |
| **- 제외** (excluded) | Drafts, docs-only PRs, and fork PRs blocked by configuration |

| Key / Input | Action |
| --- | --- |
| `↑` / `↓` | Move between PRs; scroll one line in the detail and log views |
| `PgUp` / `PgDn`, `Home` / `End` | Move one page; jump to the start / end |
| `Enter` | Act on the selected PR: review a waiting PR, review a failed or interrupted one again, open the others on GitHub |
| `→` | Open the selected PR's detail |
| `a` | Turn automatic review (the daemon) on or off |
| `←` / `Esc` | Back to the list |
| `o` | Open the selected PR on GitHub |
| `r` | Refresh the PR list |
| `l` | Full log; `e` switches between all events, errors only and job output |
| `,` | **설정** (settings): add or switch repositories, GitHub account, updates, reviewer status |
| `x` / `Ctrl+C` | Stop the review started from the dashboard |
| `?` | Show all keys (any key closes it) |
| `m` | Release mouse capture for terminal text selection |
| `q` | Quit and restore terminal |

`j` / `k`, `g` / `G` and `Ctrl-d` / `Ctrl-u` also work.

- A review asks first and names the PR and the reviewers. `Enter` runs it, `p` only previews it (no model call, no comment) and `Esc` cancels. Turning automatic review on or off, stopping a review, and quitting during one also ask.
- Only one review runs at a time. If another one is running, the dashboard says so and does not queue yours.
- The PR list is read from GitHub when the dashboard opens, when a job started here ends, and every 60 seconds, up to 30 PRs per repository. A repository that cannot be read keeps its previous rows, with a notice below the list.
- From 80 columns the list and the detail sit side by side; below that one is shown at a time.
- Output of a running job appears in the lower part of the screen; `l` shows its latest 1,000 lines.
- **리뷰어** (reviewers) in the settings shows whether each enabled CLI can be started. Run `a2review doctor --smoke` to check model sign-in too. Press `Enter` to switch a reviewer on or off; edit `config.toml` to add one or change its model.
- `a2review --plain` prints a status summary and commands, then exits. Redirected streams, CI, and `TERM=dumb` do the same. The numbered menu of earlier versions is gone; the printed commands cover the same tasks.
- `NO_COLOR=1` keeps the dashboard while disabling color and emphasis.
- `a2review --json` is shorthand for `a2review status --json`.
- **Interrupt behavior (macOS/Linux):** stopping a review, by `x`, `Ctrl+C` or quitting, also stops its model process. The PR is then shown as interrupted and can be reviewed again. **Closing the dashboard does not stop automatic review.** Press `a` or run `a2review daemon uninstall` to turn it off.

## 3. Authentication & Repository Management

Authentication is delegated to `gh`; A2Review never requests, stores, or prints GitHub tokens.

```bash
# GitHub authentication (delegated to gh)
a2review auth status               # active account; exits nonzero if unauthenticated
a2review auth login                # browser login via gh
a2review auth logout               # logs out of gh (affects other gh clients too)

# Repository management (preserves unrelated TOML & comments)
a2review repo list
a2review repo add                  # interactive discovery, search, and multi-select
a2review repo add owner/repo       # manual add (no gh login required)
a2review repo disable owner/repo
a2review repo enable owner/repo
a2review repo remove owner/repo
```

When **adding a new repo**, opt in to pinned local Git evidence as follows. For an existing repo choose **저장소 관리 (Repository management) → Change review context**:

```bash
a2review repo add owner/repo \
  --context-mode worktree-readonly \
  --local-path "/absolute/path/to/checkout"
```

You can also create a starter config directly:

```bash
a2review init --repo owner/repo
```

Use `--config /path/to/config.toml` on any command to target an alternative config file.

## 4. CLI Execution Modes

The examples below assume one enabled repo; otherwise pass `--repo owner/repo` to `review` or `verify`. A dry run reads PR information via `gh` but does not execute the model/check or post a comment. A live review may use provider quota and post to GitHub.

```bash
# 1. Dry-run a single PR (prints target reviewer & plan without posting)
a2review review 42 --dry-run
a2review review 42 --repo owner/repo --dry-run

# 2. Run a live review on a single PR (JSON output supported)
a2review review 42
a2review review 42 --json

# 3. Foreground watch (reloads config between polls; Ctrl+C to stop)
a2review watch --interval 60
a2review watch --once --dry-run

# 4. Background OS daemon (macOS launchd / Linux systemd --user)
a2review daemon install --interval 60
a2review daemon status
a2review daemon uninstall

# 5. Check the receipt for the current head; --require-docs disables the docs exception
a2review verify 42
a2review verify 42 --repo owner/repo --require-docs

# 6. Inspect tracked reviews & daemon state
a2review status
a2review status --json
```

> **Note on foreground watch:** Disabling or removing a repository takes effect on the next poll, not a review already in progress. If `config.toml` becomes missing or invalid, `watch` stops rather than reusing stale permissions.

For setup and logs, see the [daemon guide](daemon.md).
