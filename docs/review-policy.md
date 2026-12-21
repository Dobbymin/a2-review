# Review policy and research

[English](review-policy.md) | [한국어](review-policy.ko.md) | [README](../README.md)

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
| Execution | One-shot review, foreground watch and an optional OS daemon, with built-in `claude`, `codex`, `gemini`, `agy` and custom adapters. Authentication or quota errors do not silently switch providers. |

### Scope and roadmap

Only `diff-whitespace` ships as a deterministic check. General test, lint or schema runners are **not** available; keep those in CI. Family names and review headers are declarations, not identity attestations. Blinding is not anonymization, and a schema-valid finding can still be wrong. Use independent tests and human review for consequential changes.

### Privacy and trust

- The default `diff-only` mode obtains the PR diff via `gh` without checking out PR files. Large diffs may be truncated to `max_diff_chars`; a pass is not coverage of unseen lines. Fork reviews are off unless explicitly enabled.
- Live review sends PR content to the configured adapter, which may send it to its provider. Both context modes start the reviewer in an empty directory and remove `GH_TOKEN` and `GITHUB_TOKEN` from its environment. **Neither mode is an OS sandbox**; other credentials and files may still be accessible to that process. Use trusted adapters/accounts with only the permissions they need.
- Built-in adapters receive the prompt on standard input, so large diffs do not hit the OS argument limit. `claude` runs in print mode with no tools (`--tools ""`) and no MCP servers. `codex exec` runs read-only with `--skip-git-repo-check`, because the empty review directory is not a git repository, and its final answer is read from `--output-last-message`.
- A reply may wrap the single JSON verdict in a sentence or a code fence; the object itself is still validated strictly, and a reply with two verdict objects is rejected.
- The review is a comment, not a required GitHub status check. Enforce authorship and merge requirements in repository policy. A normal diff-only `verify` checks receipt headers, family rules and the current head, not who wrote the comment. See the verification exceptions and blocker handling below.

## PR Author Model Tagging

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

## Checking the review receipt before merging

**Interpreting `verify`.** By default, a complete file list consisting only of root `README.md` and/or `docs/*.md` (including nested Markdown) returns success as `SKIP`, not `PASS`. Root `README.ko.md` does not qualify. Automatic review skips qualifying docs-only PRs too; `verify --require-docs` demands a receipt but does not produce one. For other PRs (or with that flag), a matching cross-family `PASS` for the full current head is required. Worktree receipts must also match the current base and configured gate.

After a completed blocker, a matching receipt must be strictly newer than the local blocker and any own-account attention notice. GitHub must identify its author as an owner, member or collaborator, distinct from the PR author. A running review cannot be cleared this way. If notice delivery is uncertain, inspect the PR; after repairing a failed prerequisite, bump `policy_version` to reevaluate the same SHA. This does not reset the round limit or resend that SHA's notice.

## References

These studies cover self-preference in evaluation, agreement with user views, and coordination/verification failures in multi-agent systems, respectively.

1. Arjun Panickssery, Samuel R. Bowman & Shi Feng. [LLM Evaluators Recognize and Favor Their Own Generations](https://proceedings.neurips.cc/paper_files/paper/2024/hash/7f1f0218e45f5414c79c0679633e47bc-Abstract-Conference.html), NeurIPS 2024.
2. Mrinank Sharma et al. [Towards Understanding Sycophancy in Language Models](https://proceedings.iclr.cc/paper_files/paper/2024/hash/0105f7972202c1d4fb817da9f21a9663-Abstract-Conference.html), ICLR 2024.
3. Mert Cemri et al. [Why Do Multi-Agent LLM Systems Fail?](https://proceedings.neurips.cc/paper_files/paper/2025/hash/b1041e52d3be19f0a9bc491657488e4a-Abstract-Datasets_and_Benchmarks_Track.html), NeurIPS 2025.
