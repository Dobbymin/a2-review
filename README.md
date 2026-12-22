# A2Review

[English](README.md) | [한국어](README.ko.md) | [![CI](https://github.com/Dobbymin/a2-review/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Dobbymin/a2-review/actions/workflows/ci.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE) [![Rust stable](https://img.shields.io/badge/Rust-stable-orange.svg)](https://www.rust-lang.org/tools/install)

A2Review sends a GitHub pull request to a reviewer from a different model family and records the result against the exact commit reviewed. It posts review comments but never approves or merges a PR.

![A2Review terminal dashboard using sample repositories](assets/tui-demo.gif)

## Quick start

You need macOS or Linux, [GitHub CLI](https://cli.github.com/) 2.81 or newer, and one signed-in reviewer CLI from a different family than the implementer (e.g., `claude`, `codex`, `gemini`, or a custom CLI). The `agy` adapter is disabled by default. Every `agy` review runs with deny rules for every tool, and A2Review uses it only after `a2review doctor --smoke` has checked that your installed `agy` obeys them; until then it is skipped (`isolation_unverified`). To use it, set `enabled = true` for `agy-gemini` in `~/.config/a2review/config.toml` and run `a2review doctor --smoke`. Updating `agy` needs a new check.

```bash
cargo install --locked --git https://github.com/Dobbymin/a2-review.git a2review-cli
a2review
a2review review 42 --repo owner/repo --dry-run
a2review review 42 --repo owner/repo
```

The example builds from source and needs stable Rust. Once a [stable release](https://github.com/Dobbymin/a2-review/releases) is available, Apple Silicon Mac and Ubuntu 22.04 or newer on x86_64 or ARM64 can install without Rust instead:

```bash
mkdir a2review-download
cd a2review-download
gh release download --repo Dobbymin/a2-review --pattern install.sh
bash install.sh
```

If you already installed with Cargo, use the same steps once to replace the binary in the Cargo bin directory. Close A2Review first. If the daemon is active, do the migration during a maintenance window. Do not force an active review to stop. Start the installer only when the daemon has been stopped, and do not reopen A2Review or restart the daemon until installation finishes. If your existing binary is not in the default Cargo bin directory, set `CARGO_INSTALL_ROOT` to the directory containing its `bin` directory. The installer does not change daemon definitions, settings, or history. It refuses migration if it cannot confirm that A2Review is idle. After migration, start the daemon again only if you intend to keep using it.

From a release installation, choose **업데이트** (update) on the dashboard's `,` screen or run `a2review update`. It checks the official GitHub release digests and waits for active reviews before replacing the executable. It restores the old binary if the new binary fails its startup or configuration compatibility probe. Running watch and dashboard sessions reload at a safe boundary. Daemons keep their schedules and use the new binary at the next scheduled run.

On first launch, sign in to GitHub if prompted and select a repository. Before running the last command, replace `owner/repo` and `42` with your repo and PR number, [label the implementation model](docs/review-policy.md), and check that the selected reviewer is installed and signed in. Dry-run reads GitHub metadata but calls no model and posts nothing. A live review can send your diff to the configured provider, use its quota, and post a comment.

## What it adds to a review

| Need | What A2Review does |
| --- | --- |
| A second opinion | Excludes every detected implementation family, not just the CLI that opened the PR. |
| A review tied to code | Matches the receipt to the full PR head SHA. Optional `worktree-readonly` also binds the base and can check the pinned diff for whitespace errors without running PR code. |
| A clear stop | Returns a structured verdict. A failed configured check blocks the model call; interrupted or excess review rounds can require human attention. |

## How a review runs

1. **Detect** the implementation families from the PR and pick an eligible reviewer.
2. **Read the diff.** The default reads through `gh`; optional worktree mode uses pinned local Git evidence. If enabled, the whitespace check runs before the model.
3. **Review.** The adapter returns a structured verdict. A2Review checks the PR head again before posting.
4. **Verify.** Run `a2review verify 42 --repo owner/repo` before merging. A current receipt is not a GitHub approval. Some documentation-only PRs return `SKIP` rather than `PASS`; see the [review policy](docs/review-policy.md).

## Command reference

| Task | Command |
| --- | --- |
| Open the dashboard | `a2review` |
| Print status and commands without the dashboard | `a2review --plain` |
| Connect a repository | `a2review repo add owner/repo` |
| Install the latest stable release | `a2review update` |
| Track open PRs in the foreground | `a2review watch` |
| Run background checks | `a2review daemon install --interval 60` |
| Check the current review receipt | `a2review verify 42 --repo owner/repo` |
| Inspect recent reviews and daemon state | `a2review status --json` |

<details>
<summary>Reviewer adapters</summary>

| CLI | Family |
| --- | --- |
| `claude` | Claude |
| `codex` | GPT |
| `gemini` | Gemini |
| `agy` | Declare the actual family; the starter profile uses Gemini. |
| Custom executable | Declare its actual family and supply an argument template. |

Model IDs depend on your CLI and account. See [configuration](docs/configuration.md) to restrict reviewers or change models.

</details>

**Trust boundary:** Neither review mode is an OS sandbox. Use a trusted adapter and a least-privilege account. A large diff may be truncated, and a model verdict does not replace CI or human judgment.

## Further reading

- [Usage and dashboard keys](docs/usage.md)
- [Review policy, privacy and research](docs/review-policy.md)
- [Configuration and adapter examples](docs/configuration.md)
- [Background daemon setup and logs](docs/daemon.md)
- [Local code exploration with Graphify](docs/graphify.md)

[MIT](LICENSE)
