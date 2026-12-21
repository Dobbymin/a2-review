use crate::adapters::{build_review_prompt, run_reviewer};
use crate::config::{Config, RepoConfig};
use crate::detect::{
    count_distinct_reviewed_shas, detect_impl_families, extract_verdict_and_body,
    format_review_comment, has_valid_cross_review_for_sha, is_docs_only, select_reviewer,
};
use crate::github::GhClient;
use crate::model::{
    ContextMode, PrInfo, ReviewActionReport, ReviewRecord, ReviewStatus, SCHEMA_VERSION, Verdict,
};
use crate::store::{ProcessLock, StateStore};
use crate::worktree::WorktreeGuard;
use crate::{A2ReviewError, Result};
use chrono::Utc;
use std::fs;

fn make_report(
    repo: &str,
    pr: &PrInfo,
    status: ReviewStatus,
    reviewer_id: Option<String>,
    verdict: Option<Verdict>,
    message: impl Into<String>,
    dry_run: bool,
) -> ReviewActionReport {
    ReviewActionReport {
        schema_version: SCHEMA_VERSION,
        repo: repo.to_string(),
        pr_number: pr.number,
        head_sha: pr.head_ref_oid.to_lowercase(),
        status,
        reviewer_id,
        verdict,
        message: message.into(),
        dry_run,
    }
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
    let repo = &repo_cfg.repo;
    let head_sha = pr.head_ref_oid.to_lowercase();
    let short = &head_sha[..7.min(head_sha.len())];

    if pr.is_draft {
        on_log(&format!("  #{} @{short} — skip (draft)", pr.number));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            None,
            "Draft PR skipped",
            dry_run,
        ));
    }
    if pr.is_cross_repository && !repo_cfg.allow_fork_prs {
        on_log(&format!(
            "  #{} @{short} — skip (fork PR blocked)",
            pr.number
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            None,
            "Fork/cross-repository PR blocked by policy",
            dry_run,
        ));
    }
    if head_sha.len() != 40 || !head_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        on_log(&format!("  #{} — fail (invalid headRefOid)", pr.number));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Failed,
            None,
            None,
            "Invalid 40-char headRefOid",
            dry_run,
        ));
    }
    if is_docs_only(pr) {
        on_log(&format!("  #{} @{short} — skip (docs-only)", pr.number));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            None,
            "Docs-only PR skipped",
            dry_run,
        ));
    }

    let key = StateStore::record_key(repo, pr.number, &head_sha, &cfg.policy_version);
    if let Some(prev) = store.data.records.get(&key)
        && matches!(
            prev.status,
            ReviewStatus::Passed
                | ReviewStatus::ChangesRequested
                | ReviewStatus::Failed
                | ReviewStatus::AuthRequired
                | ReviewStatus::QuotaExceeded
        )
    {
        on_log(&format!(
            "  #{} @{short} — skip (already {:?})",
            pr.number, prev.status
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            Some(prev.reviewer_id.clone()),
            prev.verdict,
            format!(
                "Already processed for SHA {} ({:?})",
                &head_sha[..7],
                prev.status
            ),
            dry_run,
        ));
    }

    if let Some(existing_verdict) = has_valid_cross_review_for_sha(&pr.comments, &head_sha) {
        on_log(&format!(
            "  #{} @{short} — skip (already reviewed: {existing_verdict})",
            pr.number
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            Some(existing_verdict),
            format!("Valid cross-model review already exists on PR ({existing_verdict})"),
            dry_run,
        ));
    }

    let det = detect_impl_families(pr);
    let review_unknown = repo_cfg.review_unknown.unwrap_or(cfg.review_unknown);
    if det.families.is_empty() && !review_unknown {
        on_log(&format!(
            "  #{} @{short} — skip (impl model unknown)",
            pr.number
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            None,
            "Implementation model family not detected (set Implemented-By header or impl:* label)",
            dry_run,
        ));
    }

    let prior_reviews = count_distinct_reviewed_shas(&pr.comments);
    if prior_reviews > cfg.max_rereviews_per_pr {
        on_log(&format!(
            "  #{} @{short} — skip (re-review limit reached: {prior_reviews})",
            pr.number
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            None,
            format!("Re-review limit reached ({prior_reviews} reviews); human decision required"),
            dry_run,
        ));
    }

    if let Some(cap) = repo_cfg.max_reviews_per_day
        && store.today_count(repo) >= cap
    {
        on_log(&format!(
            "  #{} @{short} — quota (daily cap {cap} reached)",
            pr.number
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::QuotaExceeded,
            None,
            None,
            format!("Daily review cap ({cap}) reached for {repo}"),
            dry_run,
        ));
    }

    let Some(reviewer) = select_reviewer(&det.families, repo_cfg, &cfg.reviewers) else {
        on_log(&format!(
            "  #{} @{short} — skip (no eligible cross-family reviewer)",
            pr.number
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Skipped,
            None,
            None,
            format!(
                "No eligible cross-model reviewer for impl families {:?}",
                det.families
            ),
            dry_run,
        ));
    };

    let impl_label = if det.families.is_empty() {
        "Unknown (opted-in)".to_string()
    } else {
        det.display_label()
    };

    if dry_run {
        on_log(&format!(
            "  #{} @{short} — [dry-run] impl={impl_label} -> reviewer={} ({}/{})",
            pr.number, reviewer.id, reviewer.family, reviewer.model
        ));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Running,
            Some(reviewer.id.clone()),
            None,
            format!(
                "[DRY-RUN] Would review {}#{}@{} (impl={} [{}]) with {} ({} / {}) in {:?} mode",
                repo,
                pr.number,
                &head_sha[..7],
                impl_label,
                det.source,
                reviewer.id,
                reviewer.family,
                reviewer.model,
                repo_cfg.context_mode
            ),
            true,
        ));
    }

    on_log(&format!(
        "  #{} @{short} — impl={impl_label} -> reviewer={} ({}/{})",
        pr.number, reviewer.id, reviewer.family, reviewer.model
    ));
    on_log(&format!("  #{} fetching diff...", pr.number));
    let diff = gh.fetch_pr_diff(repo, pr.number, cfg.max_diff_chars)?;
    let prompt = build_review_prompt(repo, pr, &impl_label, &diff, repo_cfg.context_mode);

    // Prepare isolated execution directory
    let (_wt_guard, empty_dir, work_dir) = match repo_cfg.context_mode {
        ContextMode::DiffOnly => {
            let dir = cfg
                .state_dir
                .join("sandbox")
                .join(format!("pr-{}", pr.number));
            fs::create_dir_all(&dir)?;
            (None, Some(dir.clone()), dir)
        }
        ContextMode::WorktreeReadonly => {
            on_log(&format!("  #{} preparing read-only worktree...", pr.number));
            let local_path = repo_cfg.local_path.as_deref().ok_or_else(|| {
                A2ReviewError::Config(format!(
                    "repo `{repo}` uses worktree-readonly but `local_path` is not configured"
                ))
            })?;
            let guard =
                WorktreeGuard::create(local_path, &cfg.state_dir, repo, pr.number, &head_sha)?;
            let p = guard.path().to_path_buf();
            (Some(guard), None, p)
        }
    };

    on_log(&format!(
        "  #{} running {} ({})...",
        pr.number, reviewer.id, reviewer.model
    ));
    let output = run_reviewer(reviewer, &prompt, &work_dir);
    if let Some(dir) = empty_dir {
        let _ = fs::remove_dir_all(dir);
    }

    if !output.ok {
        on_log(&format!(
            "  #{} failed ({:?}): {}",
            pr.number, output.status, output.error
        ));
        let rec = ReviewRecord {
            schema_version: SCHEMA_VERSION,
            repo: repo.clone(),
            pr_number: pr.number,
            head_sha: head_sha.clone(),
            policy_version: cfg.policy_version.clone(),
            impl_families: det.families.iter().cloned().collect(),
            impl_label,
            reviewer_id: reviewer.id.clone(),
            reviewer_family: Some(reviewer.family.clone()),
            reviewer_model: reviewer.model.clone(),
            status: output.status,
            verdict: None,
            message: output.error.clone(),
            updated_at: Utc::now(),
        };
        store.data.records.insert(key, rec);
        store.save()?;
        return Ok(make_report(
            repo,
            pr,
            output.status,
            Some(reviewer.id.clone()),
            None,
            output.error,
            false,
        ));
    }

    let Some((verdict, body)) = extract_verdict_and_body(&output.text) else {
        let msg = "Reviewer output missing required `Verdict: PASS|CHANGES_REQUESTED`";
        on_log(&format!("  #{} failed: {msg}", pr.number));
        let rec = ReviewRecord {
            schema_version: SCHEMA_VERSION,
            repo: repo.clone(),
            pr_number: pr.number,
            head_sha: head_sha.clone(),
            policy_version: cfg.policy_version.clone(),
            impl_families: det.families.iter().cloned().collect(),
            impl_label,
            reviewer_id: reviewer.id.clone(),
            reviewer_family: Some(reviewer.family.clone()),
            reviewer_model: reviewer.model.clone(),
            status: ReviewStatus::Failed,
            verdict: None,
            message: msg.to_string(),
            updated_at: Utc::now(),
        };
        store.data.records.insert(key, rec);
        store.save()?;
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::Failed,
            Some(reviewer.id.clone()),
            None,
            msg,
            false,
        ));
    };

    on_log(&format!(
        "  #{} verdict={verdict} — verifying HEAD & posting comment...",
        pr.number
    ));
    // Re-verify HEAD SHA right before posting to prevent stale approvals
    let latest_sha = gh.fetch_head_sha(repo, pr.number)?;
    if latest_sha != head_sha {
        let msg = format!(
            "PR HEAD moved during review ({} -> {}); comment discarded",
            &head_sha[..7],
            &latest_sha[..7.min(latest_sha.len())]
        );
        on_log(&format!("  #{} stale HEAD — discarded", pr.number));
        return Ok(make_report(
            repo,
            pr,
            ReviewStatus::StaleHead,
            Some(reviewer.id.clone()),
            Some(verdict),
            msg,
            false,
        ));
    }

    let comment = format_review_comment(&impl_label, reviewer, &head_sha, verdict, &body);
    gh.post_comment(repo, pr.number, &comment)?;
    store.increment_today(repo);
    on_log(&format!("  #{} done ({verdict} posted)", pr.number));

    let final_status = match verdict {
        Verdict::Pass => ReviewStatus::Passed,
        Verdict::ChangesRequested => ReviewStatus::ChangesRequested,
    };
    let rec = ReviewRecord {
        schema_version: SCHEMA_VERSION,
        repo: repo.clone(),
        pr_number: pr.number,
        head_sha: head_sha.clone(),
        policy_version: cfg.policy_version.clone(),
        impl_families: det.families.iter().cloned().collect(),
        impl_label,
        reviewer_id: reviewer.id.clone(),
        reviewer_family: Some(reviewer.family.clone()),
        reviewer_model: reviewer.model.clone(),
        status: final_status,
        verdict: Some(verdict),
        message: format!("Posted {verdict} review"),
        updated_at: Utc::now(),
    };
    store.data.records.insert(key, rec);
    store.save()?;

    Ok(make_report(
        repo,
        pr,
        final_status,
        Some(reviewer.id.clone()),
        Some(verdict),
        format!("Posted {verdict} review via {}", reviewer.id),
        false,
    ))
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
    let lock_path = cfg.state_dir.join("a2review.lock");
    let Some(_lock) = ProcessLock::try_acquire(&lock_path)? else {
        on_log("lock busy (another a2review instance is running); skipping tick");
        return Ok(vec![]);
    };
    let mut store = StateStore::load(&cfg.state_dir)?;
    let gh = GhClient::new(&cfg.gh_bin);
    let mut reports = Vec::new();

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
        on_log(&format!("{}: {} open PR(s)", repo_cfg.repo, prs.len()));
        for pr in prs {
            let rep =
                review_single_pr_with_log(cfg, repo_cfg, &pr, &gh, &mut store, dry_run, on_log)?;
            reports.push(rep);
        }
    }
    Ok(reports)
}

pub fn verify_pr(
    gh: &GhClient,
    repo: &str,
    pr_number: u64,
    require_docs: bool,
) -> Result<(bool, String)> {
    let pr = gh.view_pr(repo, pr_number)?;
    if !require_docs && is_docs_only(&pr) {
        return Ok((true, format!("SKIP: {repo}#{pr_number} is docs-only")));
    }
    let head_sha = pr.head_ref_oid.to_lowercase();
    match has_valid_cross_review_for_sha(&pr.comments, &head_sha) {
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

    fn test_config(state_dir: std::path::PathBuf) -> (Config, RepoConfig) {
        let repo_cfg = RepoConfig {
            repo: "owner/demo".into(),
            local_path: None,
            context_mode: ContextMode::DiffOnly,
            allowed_reviewers: vec![],
            allow_fork_prs: false,
            review_unknown: None,
            max_reviews_per_day: Some(1),
            enabled: true,
        };
        let cfg = Config {
            policy_version: "v1".into(),
            gh_bin: "gh".into(),
            poll_interval_secs: 60,
            max_rereviews_per_pr: 2,
            max_diff_chars: 10_000,
            review_unknown: false,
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
                    adapter: AdapterKind::Agy,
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
            title: "feat: add cache".into(),
            body: "Implemented-By: Claude Code".into(),
            is_draft: false,
            is_cross_repository: false,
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
        fork_pr.is_cross_repository = true;
        let rep2 = review_single_pr(&cfg, &repo_cfg, &fork_pr, &gh, &mut store, true).unwrap();
        assert_eq!(rep2.status, ReviewStatus::Skipped);
        assert!(rep2.message.contains("Fork"));

        // Daily cap enforcement
        store.increment_today("owner/demo");
        let rep3 = review_single_pr(&cfg, &repo_cfg, &pr, &gh, &mut store, true).unwrap();
        assert_eq!(rep3.status, ReviewStatus::QuotaExceeded);

        let _ = fs::remove_dir_all(dir);
    }
}
