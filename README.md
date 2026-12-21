# A2Review

[English](README.md) | [한국어](README.ko.md)

**Auto to Review & AI to Review.** When a coding agent opens a GitHub PR, A2Review selects a reviewer outside the detected implementation families, gives it the diff, and posts the result as a PR comment. Run `a2review verify` to check the review before merging. A2Review does not approve or merge the PR on GitHub.

## Why A2Review?

1. **Shared blind spots (family bias).** A second CLI can still run the same model as the first. A2Review compares declared families, not executable names: for a PR tagged `Claude + Codex`, neither a Claude nor a GPT reviewer is eligible.
2. **Agreement instead of review (sycophancy).** An implementer's confident summary can steer the next agent. A2Review uses the diff rather than that summary, asks what could be wrong, and requires a reviewer returning `PASS` to name a specific risk it checked.
3. **Lossy handoffs.** “Already reviewed” does not say which revision was read. A2Review records the verdict against the PR head, checks the head again before posting, and in worktree mode also binds the base commit. A new head needs its own review evidence.

These are design motivations, not claims that every same-family review fails or that different vendors guarantee independence. The [research below](#references) does not measure A2Review's defect-detection rate.

## Implemented on main

| Control | What it does |
| --- | --- |
| Reviewer selection | Takes the first enabled, eligible profile. A reviewer must be outside **every** detected implementation family and satisfy any repo allowlist and directed `allowed_reviewer_pairs`. Only same-family candidates gives `same_family_blocked`; a disallowed pair is not a fallback. |
| Review input | `strip_author_metadata = true` by default removes a standalone attribution line in the title. The prompt omits the PR body, author, labels, commits, comments and implementer header regardless of that switch. It retains the title, branches, paths, diff and check results; source text can still identify authors. The posted comment retains the implementation header. |
| Deterministic check | Per-repo opt-in `deterministic_checks = ["diff-whitespace"]` checks the pinned Git diff before contacting a model. Failure stops the review (`deterministic_failed`). An unconfigured check or a normal dry-run has gate `SKIPPED`; a successful empty pinned diff skips both check and model. |
| Model verdict | The reviewer must return one structured `ReviewVerdict`. `PASS` requires at least one checked risk and no findings. `CHANGES_REQUESTED` requires a finding with severity, category, a file in the reviewed diff, line range, evidence, reproduction scenario and required change. Malformed output is a failure, not a pass. |
| Stop and escalate | One initial review plus `max_rereviews_per_pr` rereviews (default: 2). Exceeding the limit or encountering an interrupted model attempt requires human review (`needs_human`). Gate failure and human attention share at most one notice per head SHA; unconfirmed delivery is not retried automatically. A notice is not a verdict. |
| Execution | One-shot review, foreground watch and an optional OS daemon, with built-in `claude`, `codex`, `gemini` and custom adapters. `agy` is currently disabled by default and blocked during review (`isolation_unverified`) because tool-blocked read-only isolation cannot be verified; other eligible cross-family reviewers are tried via fallback. |

### Scope and roadmap

Only `diff-whitespace` ships as a deterministic check. General test, lint or schema runners are **not** available; keep those in CI. Family names and review headers are declarations, not identity attestations. Blinding is not anonymization, and a schema-valid finding can still be wrong. Use independent tests and human review for consequential changes.

### Privacy and trust

- The default `diff-only` mode obtains the PR diff via `gh` without checking out PR files. Large diffs may be truncated to `max_diff_chars`; a pass is not coverage of unseen lines. Fork reviews are off unless explicitly enabled.
- Live review sends PR content to the configured adapter, which may send it to its provider. Both context modes start the reviewer in an empty directory and remove `GH_TOKEN` and `GITHUB_TOKEN` from its environment. **Neither mode is an OS sandbox**; other credentials and files may still be accessible to that process. Use trusted adapters/accounts with only the permissions they need.
- The review is a comment, not a required GitHub status check. Enforce authorship and merge requirements in repository policy. A normal diff-only `verify` checks receipt headers, family rules and the current head, not who wrote the comment. See the verification exceptions and blocker handling below.

## Usage Guide

### 1. Prerequisites & Build

- [GitHub CLI (`gh`)](https://cli.github.com/) **2.81+**
- Recent stable Rust toolchain (Edition 2024); macOS or Linux for live reviews
- For a live review, a trusted, working reviewer CLI for a family other than the tagged implementer (e.g., `claude`, `codex`, `gemini`, or a custom CLI). The `agy` adapter is currently blocked because tool-blocked read-only isolation cannot be verified, so enable another eligible CLI (`enabled = true`) in `~/.config/a2review/config.toml` (for example, `gemini-cli` for Gemini-family reviews). The implementer's CLI need not be installed on the review host.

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

### 2. First Run & Interactive TUI Dashboard

Running `a2review` in an interactive terminal launches the fullscreen dashboard:

- On first run, A2Review offers to open the GitHub browser login (`gh`) and lets you select repositories for the active `github.com` account. Filter by keyword, move with arrow keys, mark with `Space`, and save with `Enter` (or enter `owner/repo` manually).
- Saving creates `~/.config/a2review/config.toml`; cancelling repository selection does not create this config.
- Newly added repositories default to **`diff-only`** context. Connecting a repository does not start a reviewer immediately, but an **already running daemon** will pick up its PRs on the next poll. Before enabling private repositories, verify which reviewer CLIs are enabled and preview with **Dry-run Check**.

#### Dashboard Navigation

| Key / Input | Action |
| --- | --- |
| `1` / `2` / `3` | Switch panes: **1 Repos**, **2 Stream**, **3 Menu** |
| `Enter` / `Space` | Toggle the selected repository in **Repos**; run the selected action in **Menu** |
| `j` / `k` or Arrow keys | Move / scroll |
| `Ctrl-d` / `Ctrl-u` | Scroll 12 lines down / up |
| `g` / `G` | Jump to top / bottom |
| `m` | Release mouse capture for terminal text selection |
| `Esc` / `s` | Stop active foreground stream |
| `q` | Quit and restore terminal |

- Switching tabs does not stop an active stream (keeps the latest 1,000 lines in memory).
- Use `a2review --plain` for the line-oriented menu (also used automatically for redirected streams, CI, and `TERM=dumb`).
- `NO_COLOR=1` keeps the dashboard while disabling color and emphasis.
- `a2review --json` is shorthand for `a2review status --json`.
- **Interrupt behavior (macOS/Linux):** `Ctrl+C` stops foreground work or detaches from a background log stream. **Detaching does not stop the installed daemon.** Use **Daemon Stop** or `a2review daemon uninstall` to stop and unregister it.

### 3. Authentication & Repository Management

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

### 4. PR Author Model Tagging

A2Review detects which model family implemented a PR using the following priority order (code fences in the PR body are ignored):

1. **PR body header** (recommended). Put one plain line outside triple backticks; list all implementers on the same line, as the first recognized header wins:
   ```markdown
   Implemented-By: Claude + Codex
   ```
   Also matches `구현 모델:` and `impl-model:`.
2. **PR labels**: `impl:<model>`, `agent:<model>`, or `model:<model>` (e.g., `impl:claude`, `agent:codex`, `model:gemini`).
3. **Commit trailers**: `Implemented-By:` or `Co-Authored-By:` lines in PR commits.
4. **Heuristic signatures** in the PR body.

- **Mixed-family PRs:** If multiple families are detected (e.g., `claude` + `gpt`), A2Review routes the review to a **third** enabled family (e.g., `gemini`).
- **Unrecognized implementer:** Skipped by default (`review_unknown = false`). Opt in globally or per repo with `review_unknown = true`, but the actual implementation family is still unknown; do not treat the result as proof of independence.

### 5. CLI Execution Modes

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

**Interpreting `verify`.** By default, a complete file list consisting only of root `README.md` and/or `docs/*.md` (including nested Markdown) returns success as `SKIP`, not `PASS`. Root `README.ko.md` does not qualify. Automatic review skips qualifying docs-only PRs too; `verify --require-docs` demands a receipt but does not produce one. For other PRs (or with that flag), a matching cross-family `PASS` for the full current head is required. Worktree receipts must also match the current base and configured gate.

After a completed blocker, a matching receipt must be strictly newer than the local blocker and any own-account attention notice. GitHub must identify its author as an owner, member or collaborator, distinct from the PR author. A running review cannot be cleared this way. If notice delivery is uncertain, inspect the PR; after repairing a failed prerequisite, bump `policy_version` to reevaluate the same SHA. This does not reset the round limit or resend that SHA's notice.

> **Note on foreground watch:** Disabling or removing a repository takes effect on the next poll, not a review already in progress. If `config.toml` becomes missing or invalid, `watch` stops rather than reusing stale permissions.

### 6. Configuration (`~/.config/a2review/config.toml`)

This example allows reviews in both directions between Claude and GPT. Replace `owner/repo` and pick model IDs available to your own CLIs. Put global options **before** the first TOML table. An omitted `allowed_reviewer_pairs` permits otherwise eligible cross-family pairs; an empty list permits none. The commented example permits only Claude → GPT, not the reverse.

```toml
policy_version = "v1"
gh_bin = "gh"
state_dir = "~/.cache/a2review"
poll_interval_secs = 60
max_diff_chars = 80000
max_rereviews_per_pr = 2
strip_author_metadata = true
review_unknown = false
# allowed_reviewer_pairs = [{ implementer = "claude", reviewer = "gpt" }]

[[reviewers]]
id = "codex-cli"
adapter = "codex"
family = "gpt"
model = "gpt-5-codex"
timeout_secs = 300
enabled = true

[[reviewers]]
id = "claude-code"
adapter = "claude"
family = "claude"
model = "claude-sonnet-4-5"
enabled = true

[[repos]]
repo = "owner/repo"
context_mode = "diff-only"
allow_fork_prs = false
allowed_reviewers = ["codex-cli", "claude-code"]
max_reviews_per_day = 20
enabled = true
```

**Opt in to the whitespace check.** Replace the repo table above (do not add a duplicate); keep any reviewer allowlist or daily cap you want. Use macOS or Linux with system Git and a trusted, standalone full SHA-1 clone whose GitHub `origin` matches the PR repo. Linked worktrees, shallow/partial clones and alternate object stores are unsupported. Sync the exact PR base and head yourself; A2Review does not fetch them. It compares the merge base to the head in a private no-checkout worktree and does not run PR code. A fork is not eligible for this mode.

```toml
[[repos]]
repo = "owner/repo"
context_mode = "worktree-readonly"
local_path = "/absolute/path/to/trusted/full-clone"
allow_fork_prs = false
deterministic_checks = ["diff-whitespace"]
```

**Custom reviewer.** Append a reviewer table like the one below. Supply a trusted executable that accepts this argument sequence and prints a valid `ReviewVerdict` on stdout. This path is an example, not a bundled command. To use it, set `enabled = true` and include its ID in the repo's `allowed_reviewers` if restricted. Placeholder values (`{{model}}`, `{{prompt}}`, `{{prompt_file}}`, `{{work_dir}}`) expand once as argument data; do not interpolate them into a shell command. Use the real model family, not a new name for the same family.

```toml
[[reviewers]]
id = "local-qwen"
adapter = "custom"
family = { custom = "qwen" }
model = "qwen3-coder"
bin = "/absolute/path/to/trusted-review-wrapper"
args_template = ["review", "--model", "{{model}}", "--prompt-file", "{{prompt_file}}"]
timeout_secs = 300
enabled = false
```

A genuinely custom family can be selected for review, but the current receipt parser recognizes built-in family signatures. Do not rely on a receipt naming only `qwen` to satisfy `verify`. A custom wrapper for an actual GPT, Claude or Gemini model can declare its corresponding built-in family.

## References

These studies cover self-preference in evaluation, agreement with user views, and coordination/verification failures in multi-agent systems, respectively.

1. Arjun Panickssery, Samuel R. Bowman & Shi Feng. [LLM Evaluators Recognize and Favor Their Own Generations](https://proceedings.neurips.cc/paper_files/paper/2024/hash/7f1f0218e45f5414c79c0679633e47bc-Abstract-Conference.html), NeurIPS 2024.
2. Mrinank Sharma et al. [Towards Understanding Sycophancy in Language Models](https://proceedings.iclr.cc/paper_files/paper/2024/hash/0105f7972202c1d4fb817da9f21a9663-Abstract-Conference.html), ICLR 2024.
3. Mert Cemri et al. [Why Do Multi-Agent LLM Systems Fail?](https://proceedings.neurips.cc/paper_files/paper/2025/hash/b1041e52d3be19f0a9bc491657488e4a-Abstract-Datasets_and_Benchmarks_Track.html), NeurIPS 2025.

## License

[MIT](LICENSE)
