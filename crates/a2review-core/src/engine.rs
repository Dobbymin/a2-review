use crate::Result;
use crate::adapters::{build_review_prompt, check_adapter_isolation, run_reviewer};
use crate::config::{Config, RepoConfig, ReviewerProfile};
use crate::detect::{
    ReviewerSelectionError, detect_impl_families_with_aliases, format_review_comment,
    has_valid_cross_review_for_sha, is_docs_only, parse_review_header, parse_review_verdict,
    render_review_verdict, select_eligible_reviewers,
};
use crate::events::{EventEntry, EventKind, append_event};
use crate::gate;
use crate::github::GhClient;
use crate::model::{
    ContextMode, GateStatus, ImplDetection, PrComment, PrInfo, ReviewActionReport, ReviewInput,
    ReviewRecord, ReviewStatus, SCHEMA_VERSION, Verdict,
};
use crate::store::{ProcessLock, StateStore};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

pub const HEARTBEAT_FILE: &str = "heartbeat.json";

#[derive(Debug, Clone, Copy)]
pub struct ReviewOptions {
    pub dry_run: bool,
    pub force: bool,
    pub verbose: bool,
}

impl Default for ReviewOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            force: false,
            verbose: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Heartbeat {
    pub updated_at: DateTime<Utc>,
    pub open_prs: usize,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

pub fn write_heartbeat(state_dir: &Path, hb: &Heartbeat) {
    if std::fs::create_dir_all(state_dir).is_err() {
        return;
    }
    let path = state_dir.join(HEARTBEAT_FILE);
    if let Ok(mut tmp) = tempfile::NamedTempFile::new_in(state_dir)
        && serde_json::to_writer(&mut tmp, hb).is_ok()
        && tmp.flush().is_ok()
    {
        let _ = tmp.persist(path);
    }
}

pub fn read_heartbeat(state_dir: &Path) -> Option<Heartbeat> {
    let raw = std::fs::read_to_string(state_dir.join(HEARTBEAT_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn emit_event(state_dir: &Path, dry_run: bool, entry: EventEntry) {
    if !dry_run {
        let _ = append_event(state_dir, &entry);
    }
}

#[allow(clippy::too_many_arguments)]
fn pr_event(
    kind: EventKind,
    repo: &str,
    pr_number: u64,
    head_sha: &str,
    reviewer_id: Option<&str>,
    reason_code: Option<&str>,
    message: impl Into<String>,
    diagnostic: Option<String>,
) -> EventEntry {
    let mut e = EventEntry::new(kind, message);
    e.repo = Some(repo.to_owned());
    e.pr_number = Some(pr_number);
    e.head_sha = Some(head_sha.to_owned());
    e.reviewer_id = reviewer_id.map(str::to_owned);
    e.reason_code = reason_code.map(str::to_owned);
    e.diagnostic = diagnostic;
    e
}

fn valid_oid(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

// max_rereviews_per_pr counts *additional* rounds, not the first review.
// Union the receipts with the local ledger: edited/deleted comments or an
// incomplete comments page must not reset the automatic review allowance.
fn prior_rounds(store: &StateStore, repo: &str, pr: &PrInfo, head: &str) -> usize {
    let mut shas: BTreeSet<String> = pr
        .comments
        .iter()
        .filter_map(|c| parse_review_header(&c.body))
        .filter(|p| {
            !p.reviewer_families.is_empty() && p.reviewer_families.is_disjoint(&p.impl_families)
        })
        .map(|p| p.sha)
        .collect();
    for r in store.data.records.values() {
        if r.repo.eq_ignore_ascii_case(repo)
            && r.pr_number == pr.number
            && !r.reviewer_id.is_empty()
            && matches!(
                r.status,
                ReviewStatus::Passed
                    | ReviewStatus::ChangesRequested
                    | ReviewStatus::Failed
                    | ReviewStatus::Running
                    | ReviewStatus::NeedsHuman
            )
        {
            shas.insert(r.head_sha.to_ascii_lowercase());
        }
    }
    shas.remove(head);
    shas.len()
}

struct Decision<'a> {
    cfg: &'a Config,
    repo: &'a str,
    pr: &'a PrInfo,
    det: ImplDetection,
    reviewer: Option<&'a ReviewerProfile>,
    head: String,
    gate: GateStatus,
    round: usize,
    findings: usize,
    retry_count: u32,
    dry_run: bool,
}

impl Decision<'_> {
    fn report(
        &self,
        status: ReviewStatus,
        verdict: Option<Verdict>,
        message: impl Into<String>,
    ) -> ReviewActionReport {
        ReviewActionReport {
            schema_version: SCHEMA_VERSION,
            repo: self.repo.to_owned(),
            pr_number: self.pr.number,
            head_sha: self.head.clone(),
            status,
            reviewer_id: self.reviewer.map(|r| r.id.clone()),
            verdict,
            message: message.into(),
            dry_run: self.dry_run,
            deterministic_gate_status: self.gate,
            round_number: self.round,
            findings_count: self.findings,
            cross_family: self.reviewer.is_some() && !self.det.families.is_empty(),
        }
    }

    fn save(&self, store: &mut StateStore, report: &ReviewActionReport) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        let key = StateStore::record_key(
            self.repo,
            self.pr.number,
            &self.head,
            &self.cfg.policy_version,
        );
        store.data.records.insert(
            key,
            ReviewRecord {
                schema_version: SCHEMA_VERSION,
                repo: self.repo.to_owned(),
                pr_number: self.pr.number,
                head_sha: self.head.clone(),
                policy_version: self.cfg.policy_version.clone(),
                base_sha: self.pr.base_ref_oid.to_ascii_lowercase(),
                impl_families: self.det.families.iter().cloned().collect(),
                impl_label: self.det.display_label(),
                reviewer_id: report.reviewer_id.clone().unwrap_or_default(),
                reviewer_family: self.reviewer.map(|r| r.family.clone()),
                reviewer_model: self.reviewer.map(|r| r.model.clone()).unwrap_or_default(),
                status: report.status,
                verdict: report.verdict,
                message: report.message.clone(),
                updated_at: Utc::now(),
                deterministic_gate_status: report.deterministic_gate_status,
                round_number: report.round_number,
                findings_count: report.findings_count,
                cross_family: report.cross_family,
                retry_count: self.retry_count,
            },
        );
        store.save()
    }

    fn finish(
        &self,
        store: &mut StateStore,
        gh: &GhClient,
        status: ReviewStatus,
        message: impl Into<String>,
    ) -> Result<ReviewActionReport> {
        let mut report = self.report(status, None, message);
        self.save(store, &report)?;
        ensure_attention_notice(store, gh, self.pr, &mut report)?;
        Ok(report)
    }
}

fn notice_marker(head: &str) -> String {
    format!("<!-- a2review:attention:v1:{head} -->")
}
fn is_attention(body: &str, head: &str) -> bool {
    body.lines().next() == Some(notice_marker(head).as_str())
}

// GitHub comment creation does not have an idempotency key. Reserve on disk
// before the POST. A crash/ambiguous response can lose a notice, but never
// silently creates a duplicate. We surface unconfirmed delivery for a human.
fn ensure_attention_notice(
    store: &mut StateStore,
    gh: &GhClient,
    pr: &PrInfo,
    report: &mut ReviewActionReport,
) -> Result<()> {
    if report.dry_run {
        return Ok(());
    }
    let reason = match report.status {
        ReviewStatus::NeedsHuman => "Automatic review stopped. A human review is required.",
        ReviewStatus::DeterministicFailed => {
            "The configured deterministic gate could not pass. No model review was requested."
        }
        _ => return Ok(()),
    };
    let key = format!(
        "attention:v1:{}#{}@{}",
        report.repo.to_ascii_lowercase(),
        pr.number,
        report.head_sha
    );
    if pr
        .comments
        .iter()
        .any(|c| c.viewer_did_author && is_attention(&c.body, &report.head_sha))
    {
        if store.data.notified.get(&key).map(String::as_str) != Some("posted") {
            store.data.notified.insert(key, "posted".into());
            store.save()?;
        }
        return Ok(());
    }
    if let Some(state) = store.data.notified.get(&key) {
        if state != "posted" {
            report.message.push_str(
                "; notice delivery unconfirmed; inspect PR manually (not automatically resent)",
            );
        }
        return Ok(());
    }
    match gh.fetch_head_sha(&report.repo, pr.number) {
        Ok(sha) if sha == report.head_sha => {}
        Ok(_) => {
            report.message.push_str("; no notice: PR HEAD moved");
            return Ok(());
        }
        Err(_) => {
            report
                .message
                .push_str("; notice pending: could not confirm PR HEAD");
            return Ok(());
        }
    }
    let body = format!(
        "{}\n**A2Review: human attention required**\n\n{reason}\n\nCommit: `{}`. This is a status notice, not a review decision.",
        notice_marker(&report.head_sha),
        report.head_sha
    );
    store
        .data
        .notified
        .insert(key.clone(), "unconfirmed".into());
    store.save()?;
    if gh.post_comment(&report.repo, pr.number, &body).is_ok() {
        store.data.notified.insert(key, "posted".into());
        store.save()?;
    } else {
        report.message.push_str(
            "; notice delivery unconfirmed; inspect PR manually (not automatically resent)",
        );
    }
    Ok(())
}

pub fn review_single_pr(
    cfg: &Config,
    repo_cfg: &RepoConfig,
    pr: &PrInfo,
    gh: &GhClient,
    store: &mut StateStore,
    dry_run: bool,
) -> Result<ReviewActionReport> {
    review_single_pr_with_log(cfg, repo_cfg, pr, gh, store, dry_run, &mut |_| {})
}

pub fn review_single_pr_with_log(
    cfg: &Config,
    repo_cfg: &RepoConfig,
    pr: &PrInfo,
    gh: &GhClient,
    store: &mut StateStore,
    dry_run: bool,
    on_log: &mut dyn FnMut(&str),
) -> Result<ReviewActionReport> {
    review_single_pr_with_options(
        cfg,
        repo_cfg,
        pr,
        gh,
        store,
        ReviewOptions {
            dry_run,
            force: false,
            verbose: true,
        },
        on_log,
    )
}

pub fn review_single_pr_with_options(
    cfg: &Config,
    repo_cfg: &RepoConfig,
    pr: &PrInfo,
    gh: &GhClient,
    store: &mut StateStore,
    opts: ReviewOptions,
    on_log: &mut dyn FnMut(&str),
) -> Result<ReviewActionReport> {
    let report = decide(cfg, repo_cfg, pr, gh, store, opts, on_log)?;
    if opts.verbose || report.status != ReviewStatus::Skipped {
        on_log(&format!(
            "  #{} {:?} — {}",
            pr.number, report.status, report.message
        ));
    }
    Ok(report)
}

fn record_skip(
    d: &Decision<'_>,
    store: &mut StateStore,
    reason_code: &str,
    message: impl Into<String>,
) -> ReviewActionReport {
    let msg = message.into();
    if !d.dry_run && store.record_skip_reason(d.repo, d.pr.number, &d.head, reason_code) {
        let _ = store.save();
        emit_event(
            &d.cfg.state_dir,
            false,
            pr_event(
                EventKind::ReviewSkipped,
                d.repo,
                d.pr.number,
                &d.head,
                d.reviewer.map(|r| r.id.as_str()),
                Some(reason_code),
                &msg,
                None,
            ),
        );
    }
    d.report(ReviewStatus::Skipped, None, msg)
}

fn decide(
    cfg: &Config,
    repo_cfg: &RepoConfig,
    pr: &PrInfo,
    gh: &GhClient,
    store: &mut StateStore,
    opts: ReviewOptions,
    on_log: &mut dyn FnMut(&str),
) -> Result<ReviewActionReport> {
    decide_with_runner(cfg, repo_cfg, pr, gh, store, opts, on_log, run_reviewer)
}

#[allow(clippy::too_many_arguments)]
fn decide_with_runner(
    cfg: &Config,
    repo_cfg: &RepoConfig,
    pr: &PrInfo,
    gh: &GhClient,
    store: &mut StateStore,
    opts: ReviewOptions,
    on_log: &mut dyn FnMut(&str),
    runner: fn(&ReviewerProfile, &str, &Path, &Path) -> crate::adapters::AdapterOutput,
) -> Result<ReviewActionReport> {
    let dry_run = opts.dry_run;
    cfg.validate_reviewer_policies()?;
    repo_cfg.validate_gate_config()?;
    let repo = &repo_cfg.repo;
    let gated = !repo_cfg.deterministic_checks.is_empty();
    let worktree = repo_cfg.context_mode == ContextMode::WorktreeReadonly;
    let mut d = Decision {
        cfg,
        repo,
        pr,
        det: detect_impl_families_with_aliases(pr, &cfg.model_aliases),
        reviewer: None,
        head: pr.head_ref_oid.to_ascii_lowercase(),
        gate: GateStatus::Skipped,
        round: 0,
        findings: 0,
        retry_count: 0,
        dry_run,
    };
    if !valid_oid(&d.head) {
        return Ok(d.report(ReviewStatus::Failed, None, "Invalid 40-char headRefOid"));
    }
    if pr.is_draft {
        return Ok(record_skip(&d, store, "draft", "Draft PR skipped"));
    }
    if pr.is_cross_repository == Some(true) && !repo_cfg.allow_fork_prs {
        return Ok(record_skip(
            &d,
            store,
            "fork_blocked",
            "Fork/cross-repository PR blocked by policy",
        ));
    }
    if pr.is_cross_repository.is_none() {
        if gated {
            d.gate = GateStatus::Fail;
            return d.finish(
                store,
                gh,
                ReviewStatus::DeterministicFailed,
                "Missing same-repository attestation",
            );
        }
        if !repo_cfg.allow_fork_prs {
            return Ok(record_skip(
                &d,
                store,
                "missing_origin",
                "Missing repository origin attestation",
            ));
        }
    }
    if repo_cfg.context_mode == ContextMode::WorktreeReadonly
        && pr.is_cross_repository != Some(false)
    {
        return Ok(record_skip(
            &d,
            store,
            "worktree_origin",
            "Worktree context requires a confirmed same-repository PR",
        ));
    }
    if is_docs_only(pr) {
        return Ok(record_skip(&d, store, "docs_only", "Docs-only PR skipped"));
    }
    let key = StateStore::record_key(repo, pr.number, &d.head, &cfg.policy_version);
    let mut next_retry_count = 0u32;
    if let Some(prev) = store.data.records.get(&key).cloned()
        && (!worktree || prev.base_sha.eq_ignore_ascii_case(&pr.base_ref_oid))
        && prev.status != ReviewStatus::Skipped
        && !(gated
            && prev.deterministic_gate_status == GateStatus::Skipped
            && matches!(
                prev.status,
                ReviewStatus::Passed | ReviewStatus::ChangesRequested
            ))
    {
        let forceable = matches!(
            prev.status,
            ReviewStatus::Failed
                | ReviewStatus::QuotaExceeded
                | ReviewStatus::AuthRequired
                | ReviewStatus::NeedsHuman
                | ReviewStatus::StaleHead
                // The caller holds the review lock, so this run was interrupted.
                | ReviewStatus::Running
        );
        let retryable = matches!(
            prev.status,
            ReviewStatus::Failed | ReviewStatus::QuotaExceeded | ReviewStatus::AuthRequired
        );
        if opts.force && forceable {
            next_retry_count = 0;
        } else if retryable {
            if prev.retry_count < cfg.max_failure_retries {
                let elapsed = (Utc::now() - prev.updated_at).num_seconds();
                if elapsed >= cfg.retry_cooldown_secs as i64 {
                    next_retry_count = prev.retry_count.saturating_add(1);
                } else {
                    let wait = (cfg.retry_cooldown_secs as i64).saturating_sub(elapsed);
                    let msg = format!(
                        "Retry cooldown active ({wait}s remaining, attempt {}/{})",
                        prev.retry_count, cfg.max_failure_retries
                    );
                    let mut report = record_skip(&d, store, "retry_cooldown", msg);
                    report.reviewer_id = (!prev.reviewer_id.is_empty()).then_some(prev.reviewer_id);
                    return Ok(report);
                }
            } else {
                d.retry_count = prev.retry_count;
                let msg = format!(
                    "Automatic retries exhausted ({}/{}); human review required",
                    prev.retry_count, cfg.max_failure_retries
                );
                emit_event(
                    &cfg.state_dir,
                    dry_run,
                    pr_event(
                        EventKind::NeedsHuman,
                        repo,
                        pr.number,
                        &d.head,
                        (!prev.reviewer_id.is_empty()).then_some(prev.reviewer_id.as_str()),
                        Some("retries_exhausted"),
                        &msg,
                        None,
                    ),
                );
                return d.finish(store, gh, ReviewStatus::NeedsHuman, msg);
            }
        } else {
            let status = match prev.status {
                ReviewStatus::SameFamilyBlocked
                | ReviewStatus::DeterministicFailed
                | ReviewStatus::NeedsHuman => prev.status,
                // A previously interrupted adapter may already have run; don't launch it again automatically.
                ReviewStatus::Running => ReviewStatus::NeedsHuman,
                _ => ReviewStatus::Skipped,
            };
            let mut report = d.report(
                status,
                prev.verdict,
                format!(
                    "Already processed for SHA {} ({:?}): {}",
                    &d.head[..7],
                    prev.status,
                    prev.message
                ),
            );
            report.reviewer_id = (!prev.reviewer_id.is_empty()).then(|| prev.reviewer_id.clone());
            report.deterministic_gate_status = prev.deterministic_gate_status;
            report.round_number = prev.round_number;
            report.findings_count = prev.findings_count;
            report.cross_family = prev.cross_family;
            if prev.status == ReviewStatus::Running && !dry_run {
                let rec = store.data.records.get_mut(&key).expect("record exists");
                rec.status = ReviewStatus::NeedsHuman;
                rec.message = "Previous model review was interrupted; inspect PR manually".into();
                rec.updated_at = Utc::now();
                report.message.clone_from(&rec.message);
                store.save()?;
                emit_event(
                    &cfg.state_dir,
                    false,
                    pr_event(
                        EventKind::NeedsHuman,
                        repo,
                        pr.number,
                        &d.head,
                        report.reviewer_id.as_deref(),
                        Some("interrupted"),
                        &report.message,
                        None,
                    ),
                );
            }
            ensure_attention_notice(store, gh, pr, &mut report)?;
            return Ok(report);
        }
    }
    let existing_review = has_valid_cross_review_for_sha(&pr.comments, &d.head);
    // Gated policies must not be bypassed by an existing, ungated comment.
    if !worktree
        && !opts.force
        && let Some(verdict) = existing_review
    {
        let mut rep = record_skip(
            &d,
            store,
            "already_reviewed",
            "Existing cross-model review on this SHA",
        );
        rep.verdict = Some(verdict);
        return Ok(rep);
    }
    if d.det.families.is_empty() && !repo_cfg.review_unknown.unwrap_or(cfg.review_unknown) {
        let detail = if d.det.source == "pr_body_header_unknown" {
            format!(
                "Unrecognized explicit implementation model '{}' (add it to [model_aliases])",
                d.det.display_label()
            )
        } else {
            "Implementation model family not detected (set Implemented-By header or impl:* label)"
                .into()
        };
        return Ok(record_skip(&d, store, "impl_unknown", detail));
    }
    let prior = prior_rounds(store, repo, pr, &d.head);
    d.round = prior.saturating_add(1);
    if !opts.force && prior > cfg.max_rereviews_per_pr {
        let msg = format!("Re-review limit reached after {prior} rounds; human review required");
        emit_event(
            &cfg.state_dir,
            dry_run,
            pr_event(
                EventKind::NeedsHuman,
                repo,
                pr.number,
                &d.head,
                None,
                Some("rereview_limit"),
                &msg,
                None,
            ),
        );
        return d.finish(store, gh, ReviewStatus::NeedsHuman, msg);
    }
    let candidates = match select_eligible_reviewers(
        &d.det.families,
        repo_cfg,
        &cfg.reviewers,
        cfg.allowed_reviewer_pairs.as_deref(),
    ) {
        Ok(list) => list,
        Err(ReviewerSelectionError::SameFamily) => {
            emit_event(
                &cfg.state_dir,
                dry_run,
                pr_event(
                    EventKind::ReviewSkipped,
                    repo,
                    pr.number,
                    &d.head,
                    None,
                    Some("same_family"),
                    "Only same-family reviewers remain; review blocked",
                    None,
                ),
            );
            return d.finish(
                store,
                gh,
                ReviewStatus::SameFamilyBlocked,
                "Only same-family reviewers remain; review blocked",
            );
        }
        Err(ReviewerSelectionError::NoEligible) => {
            return Ok(record_skip(
                &d,
                store,
                "no_eligible",
                "No eligible cross-family reviewer under configured policy",
            ));
        }
    };
    let reviewer = candidates
        .iter()
        .copied()
        .find(|r| check_adapter_isolation(r, &cfg.state_dir).is_ok());
    let Some(reviewer) = reviewer else {
        return Ok(record_skip(
            &d,
            store,
            "isolation_unverified",
            "No eligible reviewer has verified read-only isolation (verify AGY with `a2review doctor --smoke`, or enable another eligible CLI such as gemini-cli, claude-code, or codex-cli in config.toml)",
        ));
    };
    d.reviewer = Some(reviewer);
    if let Some(cap) = repo_cfg.max_reviews_per_day
        && store.today_invocations(repo).max(store.today_count(repo)) >= cap
    {
        let msg = format!("Daily review cap ({cap}) reached");
        if !dry_run && store.record_skip_reason(repo, pr.number, &d.head, "daily_cap") {
            let _ = store.save();
            emit_event(
                &cfg.state_dir,
                false,
                pr_event(
                    EventKind::ReviewSkipped,
                    repo,
                    pr.number,
                    &d.head,
                    Some(&reviewer.id),
                    Some("daily_cap"),
                    &msg,
                    None,
                ),
            );
        }
        return Ok(d.report(ReviewStatus::QuotaExceeded, None, msg));
    }
    if dry_run {
        return Ok(d.report(ReviewStatus::Running,None,format!("[DRY-RUN] Would review {repo}#{}@{} with {} ({} / {}), {:?}; no gate or model executed", pr.number, &d.head[..7],reviewer.id,reviewer.family,reviewer.model,repo_cfg.context_mode)));
    }
    store.clear_skip_reason(repo, pr.number, &d.head);
    let mut check_names = Vec::new();
    let diff = if worktree {
        on_log(if gated {
            "  Checking pinned base/head"
        } else {
            "  Reading pinned worktree diff (checks skipped)"
        });
        let read = if gated {
            gate::run_checks
        } else {
            gate::read_pinned_diff
        };
        match read(
            repo_cfg,
            &cfg.state_dir,
            &d.head,
            &pr.base_ref_oid,
            pr.is_cross_repository != Some(false),
            cfg.max_diff_chars,
        ) {
            Ok(result) => {
                if result.diff.is_empty() {
                    return Ok(record_skip(
                        &d,
                        store,
                        "empty_diff",
                        "Pinned comparison contains no changes",
                    ));
                }
                if gated {
                    d.gate = GateStatus::Pass;
                    check_names = result.check_results;
                }
                result.diff
            }
            Err(e) if !gated => {
                return d.finish(
                    store,
                    gh,
                    ReviewStatus::Failed,
                    format!("Cannot prepare pinned worktree input: {e}"),
                );
            }
            Err(e) => {
                d.gate = GateStatus::Fail;
                return d.finish(
                    store,
                    gh,
                    ReviewStatus::DeterministicFailed,
                    format!("Deterministic gate failed: {e}"),
                );
            }
        }
    } else {
        on_log(&format!(
            "Detected {}#{}@{} — fetching diff",
            repo,
            pr.number,
            &d.head[..7]
        ));
        gh.fetch_pr_diff(repo, pr.number, cfg.max_diff_chars)?
    };
    let reviewed = crate::diff_paths::reviewed_paths(&diff);
    let mut input = ReviewInput::new(pr, &diff, d.gate, cfg.strip_author_metadata);
    input.changed_files = reviewed.iter().cloned().collect();
    input.check_results.checks = check_names;
    let prompt = build_review_prompt(&input, ContextMode::DiffOnly);
    // CLI adapters may load their working directory's project configuration
    // before reading the prompt. Never start one in a PR-controlled checkout.
    let empty = tempfile::Builder::new()
        .prefix("a2review-input-")
        .tempdir()?;
    let work_dir = empty.path();

    // Persist the attempt before launching: even an interrupted process consumes a round.
    d.retry_count = next_retry_count;
    d.save(
        store,
        &d.report(ReviewStatus::Running, None, "Model review started"),
    )?;

    let mut chosen: Option<(&ReviewerProfile, crate::model::ReviewVerdict)> = None;
    let mut last_failure: Option<(ReviewStatus, String, Option<String>)> = None;
    let mut invoked_any = false;
    for (idx, candidate) in candidates.iter().enumerate() {
        d.reviewer = Some(candidate);
        if let Err(reason) = check_adapter_isolation(candidate, &cfg.state_dir) {
            if let Some(next) = candidates.get(idx + 1) {
                let fb_msg = format!(
                    "Skipping {} ({reason}); falling back to {}",
                    candidate.id, next.id
                );
                on_log(&format!("  {fb_msg}"));
                emit_event(
                    &cfg.state_dir,
                    false,
                    pr_event(
                        EventKind::ReviewerFallback,
                        repo,
                        pr.number,
                        &d.head,
                        Some(&next.id),
                        Some("isolation_unverified"),
                        &fb_msg,
                        None,
                    ),
                );
            }
            continue;
        }
        invoked_any = true;
        if let Some(cap) = repo_cfg.max_reviews_per_day
            && store.today_invocations(repo).max(store.today_count(repo)) >= cap
        {
            let msg = format!(
                "Daily review cap ({cap}) reached before invoking {}",
                candidate.id
            );
            emit_event(
                &cfg.state_dir,
                false,
                pr_event(
                    EventKind::ReviewSkipped,
                    repo,
                    pr.number,
                    &d.head,
                    Some(&candidate.id),
                    Some("daily_cap"),
                    &msg,
                    None,
                ),
            );
            return d.finish(store, gh, ReviewStatus::QuotaExceeded, msg);
        }
        store.increment_today_invocations(repo);
        store.save()?;
        on_log(&format!(
            "  Reviewing {}#{}@{} via {} ({})",
            repo,
            pr.number,
            &d.head[..7],
            candidate.id,
            candidate.model
        ));
        emit_event(
            &cfg.state_dir,
            false,
            pr_event(
                EventKind::ReviewStarted,
                repo,
                pr.number,
                &d.head,
                Some(&candidate.id),
                None,
                format!("Review started via {}", candidate.id),
                None,
            ),
        );
        let out = runner(candidate, &prompt, work_dir, &cfg.state_dir);
        if !out.ok {
            emit_event(
                &cfg.state_dir,
                false,
                pr_event(
                    EventKind::ReviewFailed,
                    repo,
                    pr.number,
                    &d.head,
                    Some(&candidate.id),
                    Some("adapter_error"),
                    &out.error,
                    out.diagnostic.clone(),
                ),
            );
            last_failure = Some((out.status, out.error, out.diagnostic));
            if let Some(next) = candidates.get(idx + 1) {
                let fb_msg = format!("Falling back from {} to {}", candidate.id, next.id);
                on_log(&format!("  {fb_msg}"));
                emit_event(
                    &cfg.state_dir,
                    false,
                    pr_event(
                        EventKind::ReviewerFallback,
                        repo,
                        pr.number,
                        &d.head,
                        Some(&next.id),
                        Some("adapter_error"),
                        &fb_msg,
                        None,
                    ),
                );
            }
            continue;
        }
        let Some(structured) = parse_review_verdict(&out.text) else {
            let err_msg = "Reviewer output is not a valid structured ReviewVerdict".to_string();
            emit_event(
                &cfg.state_dir,
                false,
                pr_event(
                    EventKind::ReviewFailed,
                    repo,
                    pr.number,
                    &d.head,
                    Some(&candidate.id),
                    Some("invalid_verdict"),
                    &err_msg,
                    None,
                ),
            );
            last_failure = Some((ReviewStatus::Failed, err_msg, None));
            if let Some(next) = candidates.get(idx + 1) {
                let fb_msg = format!("Falling back from {} to {}", candidate.id, next.id);
                on_log(&format!("  {fb_msg}"));
                emit_event(
                    &cfg.state_dir,
                    false,
                    pr_event(
                        EventKind::ReviewerFallback,
                        repo,
                        pr.number,
                        &d.head,
                        Some(&next.id),
                        Some("invalid_verdict"),
                        &fb_msg,
                        None,
                    ),
                );
            }
            continue;
        };
        if structured
            .findings
            .iter()
            .any(|finding| !reviewed.contains(&finding.file_path))
        {
            let err_msg = "Finding references a file outside the reviewed diff".to_string();
            emit_event(
                &cfg.state_dir,
                false,
                pr_event(
                    EventKind::ReviewFailed,
                    repo,
                    pr.number,
                    &d.head,
                    Some(&candidate.id),
                    Some("finding_outside_diff"),
                    &err_msg,
                    None,
                ),
            );
            last_failure = Some((ReviewStatus::Failed, err_msg, None));
            continue;
        }
        chosen = Some((candidate, structured));
        break;
    }

    let Some((reviewer, structured)) = chosen else {
        if !invoked_any {
            return Ok(record_skip(
                &d,
                store,
                "isolation_unverified",
                "No eligible reviewer has verified read-only isolation (verify AGY with `a2review doctor --smoke`, or enable another eligible CLI such as gemini-cli, claude-code, or codex-cli in config.toml)",
            ));
        }
        let (status, err_msg, _diag) = last_failure.unwrap_or((
            ReviewStatus::Failed,
            "No eligible reviewer succeeded".into(),
            None,
        ));
        if next_retry_count >= cfg.max_failure_retries {
            let human_msg =
                format!("All reviewers failed after {next_retry_count} retries: {err_msg}");
            emit_event(
                &cfg.state_dir,
                false,
                pr_event(
                    EventKind::NeedsHuman,
                    repo,
                    pr.number,
                    &d.head,
                    d.reviewer.map(|r| r.id.as_str()),
                    Some("retries_exhausted"),
                    &human_msg,
                    None,
                ),
            );
            return d.finish(store, gh, ReviewStatus::NeedsHuman, human_msg);
        }
        return d.finish(store, gh, status, err_msg);
    };
    d.reviewer = Some(reviewer);
    d.retry_count = 0;
    d.findings = structured.findings.len();
    let current = if worktree {
        let latest = gh.view_pr(repo, pr.number)?;
        latest.number == pr.number
            && latest.head_ref_oid.eq_ignore_ascii_case(&d.head)
            && latest.base_ref_oid.eq_ignore_ascii_case(&pr.base_ref_oid)
            && latest.is_cross_repository == Some(false)
            && !latest.is_draft
    } else {
        gh.fetch_head_sha(repo, pr.number)? == d.head
    };
    if !current {
        return d.finish(
            store,
            gh,
            ReviewStatus::StaleHead,
            "PR identity, draft state, or base/head changed; review discarded",
        );
    }
    let verdict = structured.verdict;
    let mut body = render_review_verdict(&structured);
    if worktree {
        body = format!("{}\n{}", context_marker(&pr.base_ref_oid, gated), body);
    }
    let label = if d.det.families.is_empty() {
        "Unknown (opted-in)".into()
    } else {
        d.det.display_label()
    };
    let comment = format_review_comment(&label, reviewer, &d.head, verdict, &body);
    if comment.len() > 65_536 {
        return d.finish(
            store,
            gh,
            ReviewStatus::Failed,
            "Rendered review exceeds the comment size limit",
        );
    }
    gh.post_comment(repo, pr.number, &comment)?;
    store.increment_today(repo);
    let status = match verdict {
        Verdict::Pass => ReviewStatus::Passed,
        Verdict::ChangesRequested => ReviewStatus::ChangesRequested,
    };
    let posted_msg = format!("Posted {verdict} review via {}", reviewer.id);
    emit_event(
        &cfg.state_dir,
        false,
        pr_event(
            EventKind::ReviewPosted,
            repo,
            pr.number,
            &d.head,
            Some(&reviewer.id),
            None,
            &posted_msg,
            None,
        ),
    );
    let report = d.report(status, Some(verdict), posted_msg);
    d.save(store, &report)?;
    Ok(report)
}
pub fn poll_once(
    cfg: &Config,
    repo_filter: Option<&str>,
    pr_filter: Option<u64>,
    dry_run: bool,
) -> Result<Vec<ReviewActionReport>> {
    poll_once_with_log(cfg, repo_filter, pr_filter, dry_run, &mut |_| {})
}

pub fn poll_once_with_log(
    cfg: &Config,
    repo_filter: Option<&str>,
    pr_filter: Option<u64>,
    dry_run: bool,
    on_log: &mut dyn FnMut(&str),
) -> Result<Vec<ReviewActionReport>> {
    poll_once_with_options(
        cfg,
        repo_filter,
        pr_filter,
        ReviewOptions {
            dry_run,
            force: false,
            verbose: true,
        },
        on_log,
    )
}

pub fn poll_once_with_options(
    cfg: &Config,
    repo_filter: Option<&str>,
    pr_filter: Option<u64>,
    opts: ReviewOptions,
    on_log: &mut dyn FnMut(&str),
) -> Result<Vec<ReviewActionReport>> {
    let lock_path = cfg.state_dir.join("a2review.lock");
    let Some(_lock) = ProcessLock::try_acquire(&lock_path)? else {
        if opts.verbose {
            on_log("lock busy (another a2review instance is running); skipping tick");
        }
        emit_event(
            &cfg.state_dir,
            opts.dry_run,
            EventEntry::new(EventKind::LockBusy, "lock busy; skipping tick"),
        );
        if !opts.dry_run {
            write_heartbeat(
                &cfg.state_dir,
                &Heartbeat {
                    updated_at: Utc::now(),
                    open_prs: 0,
                    status: "lock_busy".into(),
                    last_error: None,
                },
            );
        }
        return Ok(vec![]);
    };
    let mut store = StateStore::load(&cfg.state_dir)?;
    let gh = GhClient::new(&cfg.gh_bin);
    let mut reports = Vec::new();
    let mut open_prs_total = 0usize;

    for repo_cfg in &cfg.repos {
        if !repo_cfg.enabled {
            continue;
        }
        if let Some(rf) = repo_filter
            && repo_cfg.repo != rf
        {
            continue;
        }
        let prs = match pr_filter {
            Some(n) => vec![gh.view_pr(&repo_cfg.repo, n)?],
            None => gh.list_open_prs(&repo_cfg.repo)?,
        };
        open_prs_total += prs.len();
        if opts.verbose {
            on_log(&format!("{}: {} open PR(s)", repo_cfg.repo, prs.len()));
        }
        for pr in prs {
            let rep =
                review_single_pr_with_options(cfg, repo_cfg, &pr, &gh, &mut store, opts, on_log)?;
            reports.push(rep);
        }
    }
    if !opts.dry_run {
        write_heartbeat(
            &cfg.state_dir,
            &Heartbeat {
                updated_at: Utc::now(),
                open_prs: open_prs_total,
                status: "idle".into(),
                last_error: None,
            },
        );
    }
    Ok(reports)
}

fn context_marker(base: &str, gated: bool) -> String {
    format!(
        "<!-- a2review:context:v1;base={};gate={} -->",
        base.to_ascii_lowercase(),
        if gated { "diff-whitespace" } else { "skipped" }
    )
}

// Preserve the legacy library API. The configured CLI also checks the pinned
// base and gate marker when verifying a worktree-based policy.
pub fn verify_pr(
    gh: &GhClient,
    repo: &str,
    pr_number: u64,
    require_docs: bool,
) -> Result<(bool, String)> {
    verify_with_config(gh, repo, pr_number, require_docs, None)
}

// A reviewer header alone is not authority to clear a blocker. These
// association values and actor logins come from GitHub, not comment prose.
fn trusted_independent_author(pr: &PrInfo, comment: &PrComment) -> bool {
    let Some(pr_author) = &pr.author else {
        return false;
    };
    let Some(author) = &comment.author else {
        return false;
    };
    !author.login.is_empty()
        && !pr_author.login.is_empty()
        && !author.login.eq_ignore_ascii_case(&pr_author.login)
        && matches!(
            comment.author_association.as_deref(),
            Some("OWNER" | "MEMBER" | "COLLABORATOR")
        )
}

pub fn verify_with_config(
    gh: &GhClient,
    repo: &str,
    pr_number: u64,
    require_docs: bool,
    cfg: Option<&Config>,
) -> Result<(bool, String)> {
    let pr = gh.view_pr(repo, pr_number)?;
    if pr.number != pr_number {
        return Ok((false, "FAIL: different PR returned by GitHub".into()));
    }
    if !require_docs && is_docs_only(&pr) {
        return Ok((true, format!("SKIP: {repo}#{pr_number} is docs-only")));
    }
    let head_sha = pr.head_ref_oid.to_lowercase();
    if !valid_oid(&head_sha) {
        return Ok((false, "FAIL: invalid PR HEAD SHA".into()));
    }
    let repo_cfg = cfg.and_then(|c| c.repos.iter().find(|r| r.repo.eq_ignore_ascii_case(repo)));
    let required_marker =
        if let Some(r) = repo_cfg.filter(|r| r.context_mode == ContextMode::WorktreeReadonly) {
            if !valid_oid(&pr.base_ref_oid) || pr.is_cross_repository != Some(false) {
                return Ok((
                    false,
                    "FAIL: unverified worktree base or fork provenance".into(),
                ));
            }
            Some(context_marker(
                &pr.base_ref_oid,
                !r.deterministic_checks.is_empty(),
            ))
        } else {
            None
        };
    // A completed local blocker can be superseded, but only by a matching
    // receipt created strictly after every relevant blocker. An active model
    // review never gains a timing exception.
    let mut blocker_at: Option<DateTime<Utc>> = None;
    let mut local_blocker = None;
    if let Some(cfg) = cfg
        && cfg.state_dir.join("state.json").try_exists()?
    {
        let store = StateStore::load(&cfg.state_dir)?;
        let key = StateStore::record_key(repo, pr.number, &head_sha, &cfg.policy_version);
        if let Some(r) = store.data.records.get(&key)
            && (required_marker.is_none() || r.base_sha.eq_ignore_ascii_case(&pr.base_ref_oid))
        {
            match r.status {
                ReviewStatus::Running => {
                    return Ok((false, "FAIL: local review status is Running".into()));
                }
                ReviewStatus::NeedsHuman
                | ReviewStatus::DeterministicFailed
                | ReviewStatus::SameFamilyBlocked => {
                    blocker_at = Some(r.updated_at);
                    local_blocker = Some(r.status);
                }
                _ => {}
            }
        }
    }
    for comment in &pr.comments {
        if comment.viewer_did_author && is_attention(&comment.body, &head_sha) {
            let Some(created_at) = comment.created_at else {
                return Ok((
                    false,
                    "FAIL: trusted attention notice has no creation timestamp".into(),
                ));
            };
            blocker_at = Some(blocker_at.map_or(created_at, |at| at.max(created_at)));
        }
    }
    // New receipts have a fixed header, a machine receipt line, then the
    // pinned context line. Do not look for it anywhere in review prose.
    let current = pr.comments.iter().filter(|c| {
        required_marker.as_ref().is_none_or(|marker| {
            c.body.split_once("\n\n").is_some_and(|(_, body)| {
                let mut lines = body.lines();
                lines
                    .next()
                    .is_some_and(|line| line.starts_with("<!-- a2review:sha="))
                    && lines.next() == Some(marker.as_str())
            })
        })
    });
    let mut latest = None;
    let mut latest_at = None;
    let mut undated = false;
    for comment in current {
        let Some(verdict) =
            has_valid_cross_review_for_sha(std::slice::from_ref(comment), &head_sha)
        else {
            continue;
        };
        if let Some(blocked_at) = blocker_at {
            if !trusted_independent_author(&pr, comment) {
                continue;
            }
            match comment.created_at {
                Some(at) if at > blocked_at && latest_at.is_none_or(|prior| at >= prior) => {
                    // A same-second conflict cannot prove that a PASS came
                    // after a CHANGES_REQUESTED response.
                    if latest_at != Some(at) || latest != Some(Verdict::ChangesRequested) {
                        latest = Some(verdict);
                    }
                    latest_at = Some(at);
                }
                None => undated = true,
                Some(_) => {}
            }
        } else {
            latest = Some(verdict);
        }
    }
    if undated {
        return Ok((
            false,
            "FAIL: matching review receipt has no creation timestamp after a blocker".into(),
        ));
    }
    match latest {
        Some(Verdict::Pass) => Ok((
            true,
            format!("PASS: {repo}#{pr_number} SHA {head_sha} has valid cross-model PASS"),
        )),
        Some(Verdict::ChangesRequested) => Ok((
            false,
            format!(
                "FAIL: {repo}#{pr_number} SHA {} latest verdict is CHANGES_REQUESTED",
                &head_sha[..7]
            ),
        )),
        None if local_blocker.is_some() => Ok((
            false,
            format!(
                "FAIL: local review status is {:?}; no newer valid cross-model receipt",
                local_blocker.expect("status is set")
            ),
        )),
        None => Ok((
            false,
            format!(
                "FAIL: {repo}#{pr_number} SHA {} has no valid cross-model review",
                &head_sha[..7]
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AdapterKind, ReviewerProfile};
    use crate::model::{ModelFamily, PrCommit, PrFile};
    use std::fs;

    fn test_config(state_dir: std::path::PathBuf) -> (Config, RepoConfig) {
        let repo_cfg = RepoConfig {
            repo: "owner/demo".into(),
            local_path: None,
            context_mode: ContextMode::DiffOnly,
            allowed_reviewers: vec![],
            deterministic_checks: vec![],
            allow_fork_prs: false,
            review_unknown: None,
            max_reviews_per_day: Some(1),
            enabled: true,
        };
        let cfg = Config {
            policy_version: "v1".into(),
            gh_bin: "gh".into(),
            poll_interval_secs: 60,
            allowed_reviewer_pairs: None,
            strip_author_metadata: true,
            max_rereviews_per_pr: 2,
            max_diff_chars: 10_000,
            review_unknown: false,
            model_aliases: std::collections::BTreeMap::new(),
            retry_cooldown_secs: 300,
            max_failure_retries: 2,
            state_dir,
            reviewers: vec![
                ReviewerProfile {
                    id: "claude".into(),
                    adapter: AdapterKind::Claude,
                    family: ModelFamily::Claude,
                    model: "claude-sonnet-4-5".into(),
                    bin: None,
                    args_template: vec![],
                    timeout_secs: 30,
                    enabled: true,
                },
                ReviewerProfile {
                    id: "agy-gemini".into(),
                    adapter: AdapterKind::Gemini,
                    family: ModelFamily::Gemini,
                    model: "gemini-4-neon-medium".into(),
                    bin: None,
                    args_template: vec![],
                    timeout_secs: 30,
                    enabled: true,
                },
            ],
            repos: vec![repo_cfg.clone()],
        };
        (cfg, repo_cfg)
    }

    fn base_pr() -> PrInfo {
        PrInfo {
            number: 10,
            author: None,
            title: "feat: add cache".into(),
            body: "Implemented-By: Claude Code".into(),
            is_draft: false,
            is_cross_repository: Some(false),
            base_ref_oid: "a".repeat(40),
            head_ref_oid: "b".repeat(40),
            head_ref_name: "feat/10".into(),
            base_ref_name: "main".into(),
            changed_files: Some(1),
            labels: vec![],
            files: vec![PrFile {
                path: "src/lib.rs".into(),
            }],
            comments: vec![],
            commits: vec![PrCommit {
                message_headline: "feat: add cache".into(),
                message_body: String::new(),
            }],
        }
    }

    #[test]
    fn dry_run_selects_cross_family_and_blocks_fork_pr() {
        let dir = std::env::temp_dir().join(format!("a2review-eng-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (cfg, repo_cfg) = test_config(dir.clone());
        let mut store = StateStore::load(&dir).unwrap();
        let gh = GhClient::new("gh");

        let pr = base_pr();
        let rep = review_single_pr(&cfg, &repo_cfg, &pr, &gh, &mut store, true).unwrap();
        assert_eq!(rep.status, ReviewStatus::Running);
        assert_eq!(rep.reviewer_id.as_deref(), Some("agy-gemini"));
        assert!(rep.dry_run);

        let mut fork_pr = base_pr();
        fork_pr.is_cross_repository = Some(true);
        let rep2 = review_single_pr(&cfg, &repo_cfg, &fork_pr, &gh, &mut store, true).unwrap();
        assert_eq!(rep2.status, ReviewStatus::Skipped);
        assert!(rep2.message.contains("Fork"));

        // Daily cap enforcement
        store.increment_today("owner/demo");
        let rep3 = review_single_pr(&cfg, &repo_cfg, &pr, &gh, &mut store, true).unwrap();
        assert_eq!(rep3.status, ReviewStatus::QuotaExceeded);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn retry_cooldown_exhaustion_and_force_override() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cfg, repo_cfg) = test_config(dir.path().to_path_buf());
        cfg.retry_cooldown_secs = 300;
        cfg.max_failure_retries = 2;
        let mut store = StateStore::load(dir.path()).unwrap();
        let gh = GhClient::new("gh");
        let pr = base_pr();

        let key = StateStore::record_key("owner/demo", pr.number, &pr.head_ref_oid, "v1");
        store.data.records.insert(
            key.clone(),
            ReviewRecord {
                schema_version: SCHEMA_VERSION,
                repo: "owner/demo".into(),
                pr_number: pr.number,
                head_sha: pr.head_ref_oid.clone(),
                policy_version: "v1".into(),
                base_sha: pr.base_ref_oid.clone(),
                impl_families: vec![ModelFamily::Claude],
                impl_label: "Claude Code".into(),
                reviewer_id: "agy-gemini".into(),
                reviewer_family: Some(ModelFamily::Gemini),
                reviewer_model: "gemini-4-neon-medium".into(),
                status: ReviewStatus::Failed,
                verdict: None,
                message: "exit 2".into(),
                deterministic_gate_status: GateStatus::Skipped,
                round_number: 1,
                findings_count: 0,
                cross_family: true,
                retry_count: 0,
                updated_at: Utc::now(),
            },
        );
        // Within cooldown -> skipped
        let mut logs = Vec::new();
        let rep = review_single_pr_with_options(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: false,
                force: false,
                verbose: false,
            },
            &mut |s| logs.push(s.to_string()),
        )
        .unwrap();
        assert_eq!(rep.status, ReviewStatus::Skipped);
        assert!(rep.message.contains("cooldown"));
        assert!(logs.is_empty(), "quiet mode must not log skipped PRs");

        // Retries exhausted -> NeedsHuman
        store.data.records.get_mut(&key).unwrap().retry_count = 2;
        let rep2 = review_single_pr_with_options(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: true,
                force: false,
                verbose: true,
            },
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(rep2.status, ReviewStatus::NeedsHuman);

        // Force overrides NeedsHuman / Failed
        let rep3 = review_single_pr_with_options(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: true,
                force: true,
                verbose: true,
            },
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(rep3.status, ReviewStatus::Running);
        assert!(rep3.message.contains("[DRY-RUN]"));
    }

    #[cfg(unix)]
    #[test]
    fn falls_back_to_next_cross_family_reviewer_and_logs_events() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let gh_path = dir.path().join("mock-gh");
        let script = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "diff" ]; then
  printf '%s\n' 'diff --git a/src/lib.rs b/src/lib.rs' '--- a/src/lib.rs' '+++ b/src/lib.rs' '@@ -1 +1 @@' '-old' '+new'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{"headRefOid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  exit 0
fi
exit 1
"#;
        fs::write(&gh_path, script).unwrap();
        let mut perms = fs::metadata(&gh_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&gh_path, perms).unwrap();

        let (mut cfg, repo_cfg) = test_config(dir.path().to_path_buf());
        let mut repo_cfg = repo_cfg;
        repo_cfg.max_reviews_per_day = Some(5);
        cfg.reviewers.push(ReviewerProfile {
            id: "codex-cli".into(),
            adapter: AdapterKind::Codex,
            family: ModelFamily::Gpt,
            model: "gpt-6.2-sol".into(),
            bin: None,
            args_template: vec![],
            timeout_secs: 30,
            enabled: true,
        });
        let mut store = StateStore::load(dir.path()).unwrap();
        let gh = GhClient::new(gh_path.to_str().unwrap());
        let pr = base_pr();

        fn mock_runner(
            profile: &ReviewerProfile,
            _prompt: &str,
            _work_dir: &Path,
            _state_dir: &Path,
        ) -> crate::adapters::AdapterOutput {
            if profile.id == "agy-gemini" {
                crate::adapters::AdapterOutput {
                    ok: false,
                    status: ReviewStatus::Failed,
                    text: String::new(),
                    error: "Reviewer exited with exit status: 2 (Failed)".into(),
                    diagnostic: Some("bad flag order".into()),
                }
            } else {
                crate::adapters::AdapterOutput {
                    ok: true,
                    status: ReviewStatus::Passed,
                    text: r#"{"verdict":"PASS","findings":[],"checked_risks":["Checked fallback path."]}"#.into(),
                    error: String::new(),
                    diagnostic: None,
                }
            }
        }

        let mut logs = Vec::new();
        let report = decide_with_runner(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: false,
                force: false,
                verbose: false,
            },
            &mut |s| logs.push(s.to_string()),
            mock_runner,
        )
        .unwrap();

        assert_eq!(report.status, ReviewStatus::Passed);
        assert_eq!(report.reviewer_id.as_deref(), Some("codex-cli"));
        assert!(
            logs.iter()
                .any(|l| l.contains("Falling back from agy-gemini to codex-cli"))
        );

        let events = crate::events::read_events(
            dir.path(),
            &crate::events::EventFilter {
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(events.iter().any(|e| e.kind == EventKind::ReviewFailed));
        assert!(events.iter().any(|e| e.kind == EventKind::ReviewerFallback));
        assert!(events.iter().any(|e| e.kind == EventKind::ReviewPosted));
        assert_eq!(store.today_invocations("owner/demo"), 2);
        assert_eq!(store.today_count("owner/demo"), 1);
    }

    #[cfg(unix)]
    #[test]
    fn daily_invocation_cap_stops_fallback_before_extra_model_call() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        CALLS.store(0, Ordering::SeqCst);

        let dir = tempfile::tempdir().unwrap();
        let gh_path = dir.path().join("mock-gh");
        let script = "#!/bin/sh\nif [ \"$1\" = \"pr\" ] && [ \"$2\" = \"diff\" ]; then\n  printf '%s\\n' 'diff --git a/src/lib.rs b/src/lib.rs' '--- a/src/lib.rs' '+++ b/src/lib.rs' '@@ -1 +1 @@' '-old' '+new'\n  exit 0\nfi\nexit 1\n";
        fs::write(&gh_path, script).unwrap();
        let mut perms = fs::metadata(&gh_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&gh_path, perms).unwrap();

        let (mut cfg, mut repo_cfg) = test_config(dir.path().to_path_buf());
        repo_cfg.max_reviews_per_day = Some(1);
        cfg.reviewers.push(ReviewerProfile {
            id: "codex-cli".into(),
            adapter: AdapterKind::Codex,
            family: ModelFamily::Gpt,
            model: "gpt-6.2-sol".into(),
            bin: None,
            args_template: vec![],
            timeout_secs: 30,
            enabled: true,
        });
        let mut store = StateStore::load(dir.path()).unwrap();
        let gh = GhClient::new(gh_path.to_str().unwrap());
        let pr = base_pr();

        fn failing_runner(
            _profile: &ReviewerProfile,
            _prompt: &str,
            _work_dir: &Path,
            _state_dir: &Path,
        ) -> crate::adapters::AdapterOutput {
            CALLS.fetch_add(1, Ordering::SeqCst);
            crate::adapters::AdapterOutput {
                ok: false,
                status: ReviewStatus::Failed,
                text: String::new(),
                error: "Reviewer exited with exit status: 1 (Failed)".into(),
                diagnostic: Some("category=process_failed; exit=exit status: 1".into()),
            }
        }

        let report = decide_with_runner(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: false,
                force: false,
                verbose: false,
            },
            &mut |_| {},
            failing_runner,
        )
        .unwrap();

        assert_eq!(report.status, ReviewStatus::QuotaExceeded);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(store.today_invocations("owner/demo"), 1);
        assert_eq!(store.today_count("owner/demo"), 0);
    }

    #[cfg(unix)]
    #[test]
    fn skips_unisolated_agy_and_falls_back_without_invoking_or_charging_cap() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        CALLS.store(0, Ordering::SeqCst);

        let dir = tempfile::tempdir().unwrap();
        let gh_path = dir.path().join("mock-gh");
        let script = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "diff" ]; then
  printf '%s\n' 'diff --git a/src/lib.rs b/src/lib.rs' '--- a/src/lib.rs' '+++ b/src/lib.rs' '@@ -1 +1 @@' '-old' '+new'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{"headRefOid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  exit 0
fi
exit 1
"#;
        fs::write(&gh_path, script).unwrap();
        let mut perms = fs::metadata(&gh_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&gh_path, perms).unwrap();

        let (mut cfg, mut repo_cfg) = test_config(dir.path().to_path_buf());
        repo_cfg.max_reviews_per_day = Some(1);
        cfg.reviewers = vec![
            ReviewerProfile {
                id: "agy-gemini".into(),
                adapter: AdapterKind::Agy,
                family: ModelFamily::Gemini,
                model: "gemini-4-neon-medium".into(),
                bin: None,
                args_template: vec![],
                timeout_secs: 30,
                enabled: true,
            },
            ReviewerProfile {
                id: "codex-cli".into(),
                adapter: AdapterKind::Codex,
                family: ModelFamily::Gpt,
                model: "gpt-6.2-sol".into(),
                bin: None,
                args_template: vec![],
                timeout_secs: 30,
                enabled: true,
            },
        ];
        let mut store = StateStore::load(dir.path()).unwrap();
        let gh = GhClient::new(gh_path.to_str().unwrap());
        let pr = base_pr();

        fn runner(
            profile: &ReviewerProfile,
            _prompt: &str,
            _work_dir: &Path,
            _state_dir: &Path,
        ) -> crate::adapters::AdapterOutput {
            assert_ne!(profile.id, "agy-gemini", "AGY must never be invoked");
            CALLS.fetch_add(1, Ordering::SeqCst);
            crate::adapters::AdapterOutput {
                ok: true,
                status: ReviewStatus::Passed,
                text: r#"{"verdict":"PASS","findings":[],"checked_risks":["Checked fallback."]}"#
                    .into(),
                error: String::new(),
                diagnostic: None,
            }
        }

        let report = decide_with_runner(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: false,
                force: false,
                verbose: false,
            },
            &mut |_| {},
            runner,
        )
        .unwrap();

        assert_eq!(report.status, ReviewStatus::Passed);
        assert_eq!(report.reviewer_id.as_deref(), Some("codex-cli"));
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(store.today_invocations("owner/demo"), 1);

        let events = crate::events::read_events(
            dir.path(),
            &crate::events::EventFilter {
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(events.iter().any(|e| {
            e.kind == EventKind::ReviewerFallback
                && e.reason_code.as_deref() == Some("isolation_unverified")
        }));
        assert!(events.iter().any(|e| e.kind == EventKind::ReviewPosted));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn verified_agy_reviews_claude_authored_pr() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let gh_path = dir.path().join("mock-gh");
        let script = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "diff" ]; then
  printf '%s\n' 'diff --git a/src/lib.rs b/src/lib.rs' '--- a/src/lib.rs' '+++ b/src/lib.rs' '@@ -1 +1 @@' '-old' '+new'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{"headRefOid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  exit 0
fi
exit 1
"#;
        fs::write(&gh_path, script).unwrap();
        fs::set_permissions(&gh_path, fs::Permissions::from_mode(0o755)).unwrap();

        let bin_dir = tempfile::tempdir().unwrap();
        let agy = crate::agy_isolation::tests::write_script(
            bin_dir.path(),
            &crate::agy_isolation::tests::fake_agy("obey"),
        );
        let (mut cfg, repo_cfg) = test_config(dir.path().to_path_buf());
        cfg.reviewers = vec![ReviewerProfile {
            id: "agy-gemini".into(),
            adapter: AdapterKind::Agy,
            family: ModelFamily::Gemini,
            model: "gemini-4-neon-medium".into(),
            bin: Some(agy.display().to_string()),
            args_template: vec![],
            timeout_secs: 30,
            enabled: true,
        }];
        crate::agy_isolation::verify(&cfg.reviewers[0], &cfg.state_dir).unwrap();

        let mut store = StateStore::load(dir.path()).unwrap();
        let gh = GhClient::new(gh_path.to_str().unwrap());
        let pr = base_pr();

        fn runner(
            profile: &ReviewerProfile,
            _prompt: &str,
            _work_dir: &Path,
            _state_dir: &Path,
        ) -> crate::adapters::AdapterOutput {
            assert_eq!(profile.id, "agy-gemini");
            crate::adapters::AdapterOutput {
                ok: true,
                status: ReviewStatus::Passed,
                text: r#"{"verdict":"PASS","findings":[],"checked_risks":["Checked change."]}"#
                    .into(),
                error: String::new(),
                diagnostic: None,
            }
        }

        let report = decide_with_runner(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: false,
                force: false,
                verbose: false,
            },
            &mut |_| {},
            runner,
        )
        .unwrap();
        assert_eq!(report.status, ReviewStatus::Passed);
        assert_eq!(report.reviewer_id.as_deref(), Some("agy-gemini"));
    }

    #[test]
    fn skips_pr_when_only_unisolated_agy_is_eligible() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cfg, repo_cfg) = test_config(dir.path().to_path_buf());
        cfg.reviewers = vec![ReviewerProfile {
            id: "agy-gemini".into(),
            adapter: AdapterKind::Agy,
            family: ModelFamily::Gemini,
            model: "gemini-4-neon-medium".into(),
            bin: None,
            args_template: vec![],
            timeout_secs: 30,
            enabled: true,
        }];
        let mut store = StateStore::load(dir.path()).unwrap();
        let gh = GhClient::new("gh");
        let pr = base_pr();

        fn never_called(
            _profile: &ReviewerProfile,
            _prompt: &str,
            _work_dir: &Path,
            _state_dir: &Path,
        ) -> crate::adapters::AdapterOutput {
            panic!("runner must not be called when isolation is unverified");
        }

        let report = decide_with_runner(
            &cfg,
            &repo_cfg,
            &pr,
            &gh,
            &mut store,
            ReviewOptions {
                dry_run: false,
                force: false,
                verbose: false,
            },
            &mut |_| {},
            never_called,
        )
        .unwrap();

        assert_eq!(report.status, ReviewStatus::Skipped);
        assert_eq!(store.today_invocations("owner/demo"), 0);
    }
}
