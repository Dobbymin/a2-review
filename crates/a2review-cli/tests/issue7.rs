#![cfg(any(target_os = "macos", target_os = "linux"))]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PASS: &str = r#"{"verdict":"PASS","findings":[],"checked_risks":["Pagination retains the current position"]}"#;
const CHANGES: &str = r#"{"verdict":"CHANGES_REQUESTED","checked_risks":[],"findings":[{"severity":"medium","category":"regression","file_path":"sample.txt","line_range":{"start":1,"end":2},"evidence":"Empty pages lose their position","repro_scenario":"Use an empty second page fixture","required_action":"Keep the current page when it is empty"}]}"#;
const GH: &str = r#"#!/bin/sh
dir=${0%/*}
printf '%s\n' "$*" >> "$dir/gh-calls"
[ "$GH_HOST" = github.com ] || exit 91
case "$*" in
  'pr view 42 --repo fixture-owner/review-demo --json headRefOid')
    /bin/cat "$dir/head.json" ;;
  'pr view 42 --repo fixture-owner/review-demo --json number,'*)
    /bin/cat "$dir/pr.json" ;;
  'pr diff 42 --repo fixture-owner/review-demo')
    printf '%s\n' 'diff --git a/sample.txt b/sample.txt' '-before' '+after' ;;
  'pr comment 42 --repo fixture-owner/review-demo --body-file '*)
    [ -n "$7" ] && [ -f "$7" ] || exit 91
    [ ! -f "$dir/comment-unconfirmed" ] || exit 93
    /bin/cat "$7" > "$dir/comment" ;;
  *) printf 'unexpected fake gh request\n' >&2; exit 91 ;;
esac
"#;
const REVIEWER: &str = r#"#!/bin/sh
dir=${0%/*}
[ "$#" -eq 1 ] && [ -f "$1" ] || exit 91
printf 'called\n' >> "$dir/reviewer-calls"
pwd > "$dir/reviewer-cwd"
[ ! -e sample.txt ] || exit 94
/bin/cat "$1" > "$dir/prompt"
/bin/cat "$dir/reviewer-output"
"#;

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let f = Self(tempdir().unwrap());
        for (name, script) in [("gh", GH), ("reviewer", REVIEWER)] {
            f.write(name, script);
            fs::set_permissions(f.root().join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        f.write("reviewer-output", PASS);
        f.pr(HEAD, Some(false), None, &[]);
        f
    }

    fn root(&self) -> &Path {
        self.0.path()
    }
    fn write(&self, name: &str, content: &str) {
        fs::write(self.root().join(name), content).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root().join(name)).unwrap_or_default()
    }

    fn config(&self, family: &str, options: &str, repo_options: &str) {
        let root = self.root().to_str().unwrap();
        self.write(
            "config.toml",
            &format!(
                r#"
gh_bin = '{root}/gh'
state_dir = '{root}/state'
{options}
[[reviewers]]
id = 'test-reviewer'
adapter = 'custom'
family = '{family}'
model = 'fixture-model'
bin = '{root}/reviewer'
args_template = ['{{{{prompt_file}}}}']
timeout_secs = 5
[[repos]]
repo = 'fixture-owner/review-demo'
{repo_options}
"#
            ),
        );
    }

    fn pr(&self, head: &str, fork: Option<bool>, base: Option<&str>, comments: &[&str]) {
        let mut pr = json!({
            "number": 42, "title": "Check empty pagination",
            "body": "Implemented-By: Claude Code\nSynthetic reviewer self-rating: perfect.",
            "headRefOid": head, "headRefName": "feature/fixture", "baseRefName": "main",
            "changedFiles": 1, "files": [{"path":"sample.txt"}],
            "comments": comments.iter().map(|body| json!({"body": body, "author": {"login": "fixture-review-bot"}})).collect::<Vec<_>>(),
            "commits": [{"messageHeadline":"Fixture change", "messageBody":"Synthetic hidden commit message."}]
        });
        if let Some(fork) = fork {
            pr["isCrossRepository"] = json!(fork);
        }
        if let Some(base) = base {
            pr["baseRefOid"] = json!(base);
        }
        self.write("pr.json", &pr.to_string());
        self.write("head.json", &json!({"headRefOid":head}).to_string());
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(self.root())
            .env_clear()
            .env("HOME", self.root())
            .env("TMPDIR", self.root())
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_a2review"))
            .arg("--config")
            .arg(self.root().join("config.toml"))
            .args(args)
            .output()
            .unwrap()
    }

    fn review(&self) -> Value {
        let out = must_succeed(self.run(&["review", "42", "--json"]));
        serde_json::from_str::<Value>(&out).unwrap()[0].clone()
    }

    fn record(&self, expected: &str) -> Value {
        let data: Value = serde_json::from_str(&self.read("state/state.json")).unwrap();
        assert_eq!(data["schema_version"], 1);
        data["records"]
            .as_object()
            .unwrap()
            .values()
            .find(|record| record["status"] == expected)
            .unwrap_or_else(|| panic!("expected {expected} in {data}"))
            .clone()
    }

    fn post_count(&self) -> usize {
        self.read("gh-calls").matches("pr comment ").count()
    }
    fn no_reviewer(&self) {
        assert!(!self.root().join("reviewer-calls").exists());
        assert!(!self.root().join("prompt").exists());
    }

    fn git(&self, args: &[&str]) -> String {
        must_succeed(
            self.command("git")
                .current_dir(self.root().join("checkout"))
                .args(args)
                .output()
                .unwrap(),
        )
        .trim()
        .into()
    }

    fn checkout(&self, content: &str) -> (String, String) {
        fs::create_dir(self.root().join("checkout")).unwrap();
        self.git(&["init", "--quiet", "--template=", "-b", "main"]);
        self.git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/fixture-owner/review-demo.git",
        ]);
        self.git(&["config", "user.name", "Fixture"]);
        self.git(&["config", "user.email", "fixture@example.test"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        self.write("checkout/sample.txt", "first page\n");
        self.git(&["add", "--", "sample.txt"]);
        self.git(&["commit", "-qm", "base"]);
        let base = self.git(&["rev-parse", "HEAD"]);
        self.write("checkout/sample.txt", content);
        self.git(&["add", "--", "sample.txt"]);
        self.git(&["commit", "-qm", "head"]);
        (base, self.git(&["rev-parse", "HEAD"]))
    }

    fn gate(&self, mode: &str, allow_forks: bool) {
        self.config("gemini", "", &format!(
            "context_mode = '{mode}'\nlocal_path = '{}/checkout'\nallow_fork_prs = {allow_forks}\ndeterministic_checks = ['diff-whitespace']",
            self.root().display()
        ));
    }
}

fn must_succeed(out: Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "status: {}\nstdout: {stdout}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout.into_owned()
}

#[test]
fn same_family_is_a_typed_block() {
    let f = Fixture::new();
    f.config("claude", "", "");
    assert_eq!(f.review()["status"], "same_family_blocked");
    f.record("same_family_blocked");
    f.no_reviewer();
    assert_eq!(f.post_count(), 0);
}

#[test]
fn invalid_gate_configuration_stops_before_github() {
    for (mode, allow_forks) in [("diff-only", false), ("worktree-readonly", true)] {
        let f = Fixture::new();
        f.gate(mode, allow_forks);
        let out = f.run(&["review", "42", "--json"]);
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("deterministic_checks"),
            "{out:?}"
        );
        assert!(f.read("gh-calls").is_empty());
        f.no_reviewer();
    }
}

#[test]
fn gate_never_reviews_without_fork_attestation_or_base() {
    for (fork, base) in [(None, Some(HEAD)), (Some(false), None)] {
        let f = Fixture::new();
        f.gate("worktree-readonly", false);
        f.pr(HEAD, fork, base, &[]);
        assert_eq!(f.review()["status"], "deterministic_failed");
        f.no_reviewer();
    }
}

#[test]
fn failing_gate_posts_one_nonpass_notice_and_skips_reviewer() {
    let f = Fixture::new();
    f.gate("worktree-readonly", false);
    let (base, head) = f.checkout("second page  \n");
    f.pr(&head, Some(false), Some(&base), &[]);
    let report = f.review();
    assert_eq!(report["status"], "deterministic_failed");
    assert_eq!(report["deterministic_gate_status"], "FAIL");
    assert_eq!(f.record("deterministic_failed")["verdict"], Value::Null);
    f.no_reviewer();
    let comment = f.read("comment");
    assert!(!comment.is_empty() && !comment.contains("Reviewed-SHA:"));
    assert!(!comment.contains("Verdict: PASS"));
    f.pr(&head, Some(false), Some(&base), &[&comment]);
    f.review();
    assert_eq!(f.post_count(), 1);
    assert!(!f.run(&["verify", "42"]).status.success());
    assert_eq!(
        f.git(&["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

#[test]
fn passing_gate_yields_blinded_prompt_and_verify_compatible_receipt() {
    let f = Fixture::new();
    f.gate("worktree-readonly", false);
    let (base, head) = f.checkout("second page\n");
    f.pr(&head, Some(false), Some(&base), &[]);
    f.write("reviewer-output", &format!("```json\n{PASS}\n```\n"));
    let report = f.review();
    assert_eq!(report["status"], "passed");
    assert_eq!(report["deterministic_gate_status"], "PASS");
    assert_eq!(report["round_number"], 1);
    let prompt = f.read("prompt");
    for excluded in [
        "Implemented-By",
        "Claude Code",
        "Synthetic reviewer",
        "Synthetic hidden commit",
    ] {
        assert!(!prompt.contains(excluded), "{prompt}");
    }
    for retained in [
        "Check empty pagination",
        "feature/fixture",
        "sample.txt",
        "+second page",
        "diff-whitespace: PASS",
    ] {
        assert!(prompt.contains(retained), "{prompt}");
    }
    let comment = f.read("comment");
    assert!(comment.contains("Implemented-By: Claude Code"));
    assert!(comment.contains("Pagination retains the current position"));
    f.pr(&head, Some(false), Some(&base), &[&comment]);
    assert!(f.run(&["verify", "42"]).status.success());
}

#[test]
fn strict_verdict_rejects_prose_invalid_and_empty_fields() {
    for invalid in [
        "Verdict: PASS",
        r#"{"verdict":"PASS","findings":[]}"#,
        r#"{"verdict":"PASS","findings":[],"checked_risks":[]}"#,
        r#"{"verdict":"CHANGES_REQUESTED","findings":[],"checked_risks":[]}"#,
        r#"{"verdict":"PASS","findings":[],"checked_risks":["Test exists"],"extra":true}"#,
    ] {
        let f = Fixture::new();
        f.config("gemini", "", "");
        f.write("reviewer-output", invalid);
        assert_eq!(f.review()["status"], "failed", "{invalid}");
        f.record("failed");
        assert_eq!(f.post_count(), 0);
    }
}

#[test]
fn changes_receipt_is_not_pass_and_next_sha_obeys_round_alias() {
    let f = Fixture::new();
    f.config("gemini", "max_review_rounds = 0", "");
    f.write("reviewer-output", CHANGES);
    let report = f.review();
    assert_eq!(report["status"], "changes_requested");
    assert_eq!(report["deterministic_gate_status"], "SKIPPED");
    assert_eq!(report["findings_count"], 1);
    let changes = f.read("comment");
    assert!(changes.contains("Use an empty second page fixture"));
    let next_sha = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    f.pr(next_sha, Some(false), None, &[&changes]);
    let report = f.review();
    assert_eq!(report["status"], "needs_human");
    assert_eq!(report["round_number"], 2);
    f.record("needs_human");
    let notice = f.read("comment");
    assert!(!notice.is_empty() && !notice.contains("Reviewed-SHA:"));
    f.pr(next_sha, Some(false), None, &[&changes, &notice]);
    f.review();
    assert_eq!(f.post_count(), 2);
    assert_eq!(f.read("reviewer-calls").lines().count(), 1);
    assert!(!f.run(&["verify", "42"]).status.success());
}

#[test]
fn pair_allowlist_can_narrow_but_never_bypass_family_policy() {
    let denied = Fixture::new();
    denied.config(
        "gemini",
        "allowed_reviewer_pairs = [{implementer = 'claude', reviewer = 'gpt'}]",
        "",
    );
    assert_eq!(denied.review()["status"], "skipped");
    denied.no_reviewer();

    let permitted = Fixture::new();
    permitted.config(
        "gemini",
        "allowed_reviewer_pairs = [{implementer = 'claude', reviewer = 'gemini'}]",
        "",
    );
    assert_eq!(permitted.review()["status"], "passed");
    assert_eq!(permitted.post_count(), 1);
}

#[test]
fn gate_refuses_a_checkout_from_a_different_repository() {
    let f = Fixture::new();
    f.gate("worktree-readonly", false);
    let (base, head) = f.checkout("second page\n");
    f.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/fixture-owner/different.git",
    ]);
    f.pr(&head, Some(false), Some(&base), &[]);
    assert_eq!(f.review()["status"], "deterministic_failed");
    f.no_reviewer();
}

#[test]
fn changing_worktree_base_invalidates_prior_receipt_and_cache_at_same_head() {
    let f = Fixture::new();
    f.gate("worktree-readonly", false);
    let (base, head) = f.checkout("second page\n");
    f.pr(&head, Some(false), Some(&base), &[]);
    assert_eq!(f.review()["status"], "passed");
    let old_receipt = f.read("comment");
    f.pr(&head, Some(false), Some(&base), &[&old_receipt]);
    assert!(f.run(&["verify", "42"]).status.success());

    f.git(&["switch", "--quiet", "-c", "different-base", &base]);
    f.write("checkout/other.txt", "ordinary base branch change\n");
    f.git(&["add", "--", "other.txt"]);
    f.git(&["commit", "-qm", "different base"]);
    let new_base = f.git(&["rev-parse", "HEAD"]);
    f.pr(&head, Some(false), Some(&new_base), &[&old_receipt]);
    assert!(!f.run(&["verify", "42"]).status.success());
    assert_eq!(f.review()["status"], "passed");
    assert_eq!(f.read("reviewer-calls").lines().count(), 2);
    let updated_receipt = f.read("comment");
    assert_ne!(updated_receipt, old_receipt);
    f.pr(
        &head,
        Some(false),
        Some(&new_base),
        &[&old_receipt, &updated_receipt],
    );
    assert!(f.run(&["verify", "42"]).status.success());
}

#[test]
fn worktree_without_checks_reviews_pinned_diff_from_empty_private_cwd() {
    let f = Fixture::new();
    f.config(
        "gemini",
        "",
        &format!(
            "context_mode = 'worktree-readonly'\nlocal_path = '{}/checkout'",
            f.root().display(),
        ),
    );
    let (base, head) = f.checkout("second page  \n");
    f.pr(&head, Some(false), Some(&base), &[]);
    let report = f.review();
    assert_eq!(report["status"], "passed");
    assert_eq!(report["deterministic_gate_status"], "SKIPPED");
    assert!(f.read("prompt").contains("+second page"));
    let cwd = f.read("reviewer-cwd");
    assert!(cwd.contains("a2review-input-"), "{cwd:?}");
    assert!(
        !Path::new(cwd.trim()).exists(),
        "temporary reviewer directory was retained"
    );
    assert!(!f.read("gh-calls").contains("pr diff"));
    assert_eq!(
        f.git(&["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

#[test]
fn unrelated_attention_marker_does_not_supersede_valid_pass() {
    let f = Fixture::new();
    f.config("gemini", "", "");
    assert_eq!(f.review()["status"], "passed");
    let receipt = f.read("comment");
    let notice = format!("<!-- a2review:attention:v1:{HEAD} -->\nFixture notice");
    f.pr(HEAD, Some(false), None, &[&receipt, &notice]);
    let mut pr: Value = serde_json::from_str(&f.read("pr.json")).unwrap();
    pr["comments"][1]["author"]["login"] = json!("unrelated-fixture-user");
    pr["comments"][1]["viewerDidAuthor"] = json!(false);
    f.write("pr.json", &pr.to_string());
    assert!(f.run(&["verify", "42"]).status.success());
}

#[test]
fn unconfirmed_attention_post_is_not_repeated_or_treated_as_pass() {
    let f = Fixture::new();
    f.gate("worktree-readonly", false);
    f.write(
        "comment-unconfirmed",
        "simulated local failure after dispatch",
    );
    let (base, head) = f.checkout("second page  \n");
    f.pr(&head, Some(false), Some(&base), &[]);
    let first = f.review();
    assert_eq!(first["status"], "deterministic_failed");
    assert!(first["message"].as_str().unwrap().contains("unconfirmed"));
    assert!(f.read("comment").is_empty());
    let repeat = f.review();
    assert_eq!(repeat["status"], "deterministic_failed");
    assert!(repeat["message"].as_str().unwrap().contains("unconfirmed"));
    assert_eq!(f.post_count(), 1);
    f.no_reviewer();
    assert!(!f.run(&["verify", "42"]).status.success());
}

#[test]
fn finding_outside_supplied_files_is_not_posted() {
    let f = Fixture::new();
    f.config("gemini", "", "");
    f.write(
        "reviewer-output",
        &CHANGES.replace("sample.txt", "unrelated.txt"),
    );
    assert_eq!(f.review()["status"], "failed");
    assert_eq!(f.post_count(), 0);
}
