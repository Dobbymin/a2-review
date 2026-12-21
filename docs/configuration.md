# Configuration

[English](configuration.md) | [한국어](configuration.ko.md) | [README](../README.md)

The default path is `~/.config/a2review/config.toml`.

## Configuration keys at a glance

| Where | Keys and defaults |
| --- | --- |
| Top level | `policy_version` (`v1`), `gh_bin` (`gh`), `state_dir` (`~/.cache/a2review`), `poll_interval_secs` (60), `max_diff_chars` (80000), `max_rereviews_per_pr` (2), `strip_author_metadata` (true), `review_unknown` (false), optional `allowed_reviewer_pairs`. |
| Each `[[reviewers]]` | `id`, `adapter`, `family`, `model`, optional `bin`, `args_template` (empty), `timeout_secs` (300), `enabled` (true). Order matters: the first eligible enabled profile is selected. |
| Each `[[repos]]` | `repo`, optional `local_path`, `context_mode` (`diff-only`), `allowed_reviewers` (empty, no restriction), `allow_fork_prs` (false), `deterministic_checks` (empty), optional `review_unknown` and `max_reviews_per_day`, `enabled` (true). |

## Examples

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

**AGY (Antigravity CLI) reviewer.** The Antigravity CLI has no read-only flag for headless runs, and its plan mode has been seen writing files there. A2Review therefore runs every `agy` review with `--settings` that deny every tool kind for that run only (`read_file(*)`, `write_file(*)`, `read_url(*)`, `execute_url(*)`, `command(*)`, `mcp(*)`); deny rules win over allow rules and over the session mode. It trusts those rules only after watching your installed `agy` obey them:

1. Set `enabled = true` for the `agy-gemini` reviewer.
2. Run `a2review doctor --smoke`. It asks `agy` to write a file twice, each time in a new empty directory: once allowed to write there (the file must appear, or the check is inconclusive), and once with the review's exact arguments, also asking it to run a shell command (neither the file nor the command's output may appear).
3. A pass is recorded in `state_dir/agy-isolation.json` for that binary's path, size, modification time, `agy --version` and the deny rules. Any change, such as updating `agy`, needs a new check. Until then the reviewer is skipped with `isolation_unverified`.

The check is a sample, not a guarantee: it does not see later changes to your global `agy` settings, such as hooks or administrator policy.
