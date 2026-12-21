# A2Review

**Auto to Review & AI to Review** — Automated cross-model AI Agent PR code reviewer.

When an AI coding agent (`Claude Code`, `Codex`, `Gemini CLI`, `Antigravity`, etc.) opens a GitHub PR, `a2review` automatically dispatches a **different model family** to review the PR, posts a structured review comment, and provides a merge-gate `verify` command.

## Features

- **Model-family cross-verification**: Enforces cross-family review by model family (`claude` / `gpt` / `gemini` / custom), not just CLI binary name. Mixed-model PRs require a reviewer from outside the entire implementation family set.
- **Built-in public CLI adapters + custom adapters**: Supports `claude`, `codex`, `gemini`, `agy`, and user-defined custom CLI command templates in `config.toml`.
- **Safe by default**:
  - `diff-only` context by default (no PR checkout); opt-in `worktree-readonly` per repository. Neither is an OS sandbox. Use only trusted reviewer adapters.
  - Fork/cross-repository PRs blocked by default.
  - GitHub tokens (`GITHUB_TOKEN`, `GH_TOKEN`) stripped from reviewer subprocesses.
  - Re-checks PR HEAD before posting; worktree mode also re-checks the base commit.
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
explicitly opt in to a pinned diff from local Git objects when adding a repo, pass
`--context-mode worktree-readonly --local-path "/absolute/path/to/checkout"`.
Repository edits preserve unrelated TOML, including comments. Use
`--config PATH` to work with an alternative configuration. Authentication is
owned by `gh`, independent of that file; A2Review doesn't request, store or
display a GitHub token.

### Review policy and deterministic checks

Set global review options before any TOML table:

```toml
strip_author_metadata = true
max_rereviews_per_pr = 2
# Optional directed allowlist (omitted = all different-family pairs):
# allowed_reviewer_pairs = [{ implementer = "claude", reviewer = "gpt" }]
```

A reviewer must be allowed for **each** detected implementation family.
An empty allowlist permits no pairs. Same-family review is never allowed.
The reviewer does not get the implementation attribution header or PR body.
The default blinding limits author metadata, but titles, branch names, paths
and diffs can still reveal identities. The final GitHub review comment retains
the implementation header for `verify`.

Opt a repository into the built-in whitespace check:

```toml
[[repos]]
repo = "owner/repo"
local_path = "/absolute/path/to/trusted/full-checkout"
context_mode = "worktree-readonly"
allow_fork_prs = false
deterministic_checks = ["diff-whitespace"]
```

All `worktree-readonly` reviews require a confirmed same-repository PR and a
trusted standalone full SHA-1 clone with matching GitHub `origin`. Linked
worktrees, shallow/partial clones and alternate object stores are unsupported.
Sync the exact PR base and head separately; A2Review does not fetch them.
It reads the pinned diff in a private no-checkout worktree and never runs PR
code or loads PR tool configuration. The trusted reviewer adapter runs from
an empty directory, not an OS sandbox. Custom adapter placeholders are
expanded once. Pass any substituted input as a distinct argument or a prompt
file; do not interpolate it into a shell script. Live bounded reviewer capture is
supported on macOS and Linux; worktree mode also requires system Git.

Checks do not run shell commands and cannot be combined with `diff-only` or
`allow_fork_prs = true`. Use diff-only for opted-in fork reviews. The gate is
`SKIPPED` when checks are unconfigured or in a dry run. Missing prerequisites
still block live worktree review. A successful empty comparison skips both
the check and the model. To re-evaluate the same commit after fixing
a failed prerequisite, increment `policy_version`. This does not reset the
round limit or resend an attention notice for the same SHA.

The initial review plus `max_rereviews_per_pr` rereviews are allowed
(`max_review_rounds` is also accepted). A failed check stops the reviewer.
Exceeding the round limit requires a human decision. These outcomes are logged,
stored and announced at most once per SHA, separately from review verdicts.
If GitHub does not confirm a comment attempt, inspect the PR manually: an
ambiguous POST is not automatically repeated. Neither notice satisfies
`verify`. Configured worktree review decisions and receipts also bind the
pinned base commit. An earlier base is not evidence for the current comparison.
A completed blocker can be cleared by a valid independent receipt created
strictly after the local blocker and any authenticated (own-account) notice.
GitHub must identify its author as an owner, member, or collaborator, and the
author must be different from the PR author.
A running review or a missing timestamp cannot establish that ordering.
Legacy diff-only verification checks format, family, verdict and HEAD, not
comment author identity. Headers are not identity attestations; enforce
trusted reviewer identity through repository policy.

`review --json`, `watch --once --json` and `status --json` include gate outcome,
review round and findings count.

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
**Daemon Stop (5)** to stop and unregister it. A comment already delivered to GitHub is not undone. On other platforms,
foreground commands retain their standard console interrupt behavior.

## License

MIT
