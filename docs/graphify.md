# Explore the code with Graphify

[English](graphify.md) | [한국어](graphify.ko.md) | [README](../README.md)

Graphify maps functions and module relationships for development. It is optional and not an A2Review runtime dependency.

## Generate or refresh the graph

From the repository root, with the Graphify CLI installed (verified version 0.9.129), run:

```sh
(
  set -e
  umask 077
  test ! -L graphify-out
  mkdir -p graphify-out
  chmod 700 graphify-out
  graphify extract . --code-only --cargo --max-workers 2
  graphify cluster-only . --no-label --no-viz
)
```

Use these local AST commands only. Do not install automatic Git hooks, enable semantic extraction or enable AI-generated community labels. Refresh after changing the source or switching branches. On macOS you can additionally run the commands under `sandbox-exec` with networking denied.

## Query

```sh
graphify query "review_single_pr"
graphify explain "verify_pr"
```

Use `graphify-out/GRAPH_REPORT.md` and `graphify-out/graph.json` to locate relevant code, then read the current source and tests. The graph can be incomplete or out of date.

## What stays local

Keep the analysis inside this repository. Do not analyze runtime configuration, cached review records, PR diffs or credentials stored elsewhere. `.graphifyignore` and `.gitignore` exclude common local settings, agent sessions, separate worktrees, build output and data files. Add any project-specific private paths before extraction. Review exclusions first and prefer a clean checkout. The output may contain source-derived information; keep it local and do not commit it or transfer it to external services.
