//! Open PRs for the board. A child process asks GitHub and reduces each PR to
//! the facts below; the dashboard sorts them against the local review state.
use super::*;
use crate::tui::state::clean;
use a2review_core::{
    adapters::check_adapter_isolation,
    config::RepoConfig,
    detect::{
        detect_impl_families_with_aliases, has_valid_cross_review_for_sha, is_docs_only,
        select_eligible_reviewers,
    },
    github::{GhClient, OPEN_PR_LIMIT},
    model::{ContextMode, GateStatus, PrInfo, ReviewRecord, ReviewStatus, Verdict},
    store::StateData,
};
use chrono::{DateTime, Utc};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

const DAILY_CAP: &str = "일일 한도";
const INTERRUPTED: &str = "중단됨";
const FETCH_THREADS: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(60);

/// One output line per PR: the capture pipe cuts lines at 4096 bytes, so
/// bodies, files and comments are evaluated in the child and never sent.
/// Order matches the fields of `PrRow`.
type Wire = (
    String,
    u64,
    String,
    String,
    String,
    bool,
    Option<bool>,
    bool,
    String,
    bool,
    Option<Verdict>,
    Vec<String>,
);
/// Ends one repository: slug, error, whether the PR list hit its limit.
type End = (String, Option<String>, bool);

#[derive(Clone, Debug)]
pub(super) struct PrRow {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub head: String,
    pub base: String,
    pub draft: bool,
    pub cross_repo: Option<bool>,
    pub docs_only: bool,
    pub impl_label: String,
    pub impl_known: bool,
    /// Verdict of a cross-model review comment already on this commit.
    pub reviewed: Option<Verdict>,
    /// Reviewers the engine would try, in order; at most three fit a line.
    pub reviewers: Vec<String>,
}

fn short(text: &str, chars: usize) -> String {
    clean(text).chars().take(chars).collect()
}

fn wire(cfg: &Config, repo: &RepoConfig, isolated: &[&str], pr: &PrInfo) -> Wire {
    let found = detect_impl_families_with_aliases(pr, &cfg.model_aliases);
    let reviewers = select_eligible_reviewers(
        &found.families,
        repo,
        &cfg.reviewers,
        cfg.allowed_reviewer_pairs.as_deref(),
    )
    .unwrap_or_default();
    (
        repo.repo.clone(),
        pr.number,
        short(&pr.title, 256),
        short(&pr.head_ref_oid, 40).to_ascii_lowercase(),
        short(&pr.base_ref_oid, 40),
        pr.is_draft,
        pr.is_cross_repository,
        is_docs_only(pr),
        short(&found.display_label(), 80),
        !found.families.is_empty(),
        has_valid_cross_review_for_sha(&pr.comments, &pr.head_ref_oid),
        reviewers
            .iter()
            .filter(|r| isolated.contains(&r.id.as_str()))
            .take(3)
            .map(|r| short(&format!("{} ({})", r.id, r.model), 80))
            .collect(),
    )
}

/// Child side. A failing repository is reported as data so the others survive.
pub(super) fn print_open_prs(path: &Path) -> Result<(), String> {
    let Some(cfg) = Config::load_optional(path).map_err(err)? else {
        return Ok(());
    };
    let repos: Vec<_> = cfg.repos.iter().filter(|r| r.enabled).collect();
    // May start the reviewer CLI to read its version, so check each one once.
    let isolated: Vec<&str> = cfg
        .reviewers
        .iter()
        .filter(|r| r.enabled && check_adapter_isolation(r, &cfg.state_dir).is_ok())
        .map(|r| r.id.as_str())
        .collect();
    for batch in repos.chunks(FETCH_THREADS) {
        std::thread::scope(|scope| {
            for repo in batch {
                let (cfg, isolated) = (&cfg, &isolated);
                scope.spawn(move || {
                    let mut out = String::new();
                    let end: End = match GhClient::new(&cfg.gh_bin).list_open_prs(&repo.repo) {
                        Ok(prs) => {
                            for pr in &prs {
                                out +=
                                    &serde_json::json!(wire(cfg, repo, isolated, pr)).to_string();
                                out.push('\n');
                            }
                            (repo.repo.clone(), None, prs.len() >= OPEN_PR_LIMIT)
                        }
                        Err(e) => (repo.repo.clone(), Some(short(&e.to_string(), 400)), false),
                    };
                    // One call, so lines of different repositories never mix.
                    println!("{out}{}", serde_json::json!(end));
                });
            }
        });
    }
    Ok(())
}

/// The last known open PRs. A failed refresh keeps the previous rows.
#[derive(Default)]
pub(super) struct Board {
    rows: BTreeMap<String, Vec<PrRow>>,
    partial: Vec<PrRow>,
    pub errors: BTreeMap<String, String>,
    pub truncated: BTreeSet<String>,
    pub updated: Option<DateTime<Local>>,
}

impl Board {
    fn line(&mut self, line: &str) {
        if let Ok(w) = serde_json::from_str::<Wire>(line) {
            self.partial.push(PrRow {
                repo: w.0,
                number: w.1,
                // JSON escapes hide control characters from the capture filter.
                title: clean(&w.2),
                head: w.3,
                base: w.4,
                draft: w.5,
                cross_repo: w.6,
                docs_only: w.7,
                impl_label: clean(&w.8),
                impl_known: w.9,
                reviewed: w.10,
                reviewers: w.11.iter().map(|r| clean(r)).collect(),
            });
        } else if let Ok((repo, error, full)) = serde_json::from_str::<End>(line) {
            let rows = std::mem::take(&mut self.partial);
            if let Some(error) = error {
                self.errors.insert(repo, clean(&error));
                return;
            }
            self.errors.remove(&repo);
            if full {
                self.truncated.insert(repo.clone());
            } else {
                self.truncated.remove(&repo);
            }
            self.rows.insert(repo, rows);
            self.updated = Some(Local::now());
        }
    }

    /// `alive`: a review holds the lock now.
    pub(super) fn cards(&self, cfg: &Config, data: &StateData, alive: bool) -> Vec<Card> {
        // Only one review runs at a time; older running records were interrupted.
        let live = data
            .records
            .values()
            .filter(|r| alive && r.status == ReviewStatus::Running)
            .map(|r| r.updated_at)
            .max();
        let mut cards: Vec<Card> = cfg
            .repos
            .iter()
            .filter(|r| r.enabled)
            .filter_map(|r| Some((r, self.rows.get(&r.repo)?)))
            .flat_map(|(repo, rows)| {
                rows.iter()
                    .map(move |row| Card::new(cfg, repo, row, data, live))
            })
            .collect();
        cards.sort_by(|a, b| {
            (a.group, &a.row.repo)
                .cmp(&(b.group, &b.row.repo))
                .then(b.row.number.cmp(&a.row.number))
        });
        cards
    }
}

/// A refresh in progress. Separate from `Pending`, which menu actions replace.
pub(super) struct Refresh {
    capture: Capture,
    started: Instant,
}

impl Refresh {
    #[cfg(unix)]
    pub(super) fn start(path: &Path) -> Result<Self, String> {
        let mut cmd = Command::new(std::env::current_exe().map_err(err)?);
        cmd.arg("--config").arg(path).args(["tui-probe", "prs"]);
        Self::spawn(cmd)
    }
    #[cfg(unix)]
    pub(super) fn spawn(cmd: Command) -> Result<Self, String> {
        Ok(Self {
            capture: Capture::spawn(cmd, None)?,
            started: Instant::now(),
        })
    }
    #[cfg(not(unix))]
    pub(super) fn start(_path: &Path) -> Result<Self, String> {
        Err("PR 목록은 macOS와 Linux에서만 볼 수 있습니다.".into())
    }

    /// Feed finished lines to the board. `Some` once the refresh is over.
    pub(super) fn poll(&mut self, board: &mut Board) -> Option<Result<(), String>> {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let done = self.capture.poll(&mut stdout, &mut stderr);
        for line in &stdout {
            board.line(line);
        }
        let result = match done {
            Ok(false) if self.started.elapsed() < TIMEOUT => return None,
            Ok(false) => Err("PR 목록 조회 시간이 초과되었습니다.".into()),
            Ok(true) => Ok(()),
            Err(e) => Err(format!(
                "PR 목록 조회 실패: {}",
                stderr.last().unwrap_or(&e)
            )),
        };
        board.partial.clear();
        Some(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Primary {
    Review,
    Retry,
    Open,
    Detail,
}

/// Board sections, in display order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Group {
    Attention,
    Running,
    Waiting,
    Done,
    Excluded,
}

impl Group {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Attention => "조치 필요",
            Self::Running => "진행 중",
            Self::Waiting => "대기",
            Self::Done => "완료",
            Self::Excluded => "제외",
        }
    }
    pub(super) fn symbol(self) -> &'static str {
        match self {
            Self::Attention => "!",
            Self::Running => "~",
            Self::Waiting => "·",
            Self::Done => "✓",
            Self::Excluded => "-",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Card {
    pub row: PrRow,
    pub group: Group,
    /// Two or three words for the list.
    pub label: &'static str,
    /// Why it is in this group, for the detail pane.
    pub reason: String,
    pub record: Option<ReviewRecord>,
}

impl Card {
    /// What Enter does.
    pub(super) fn primary(&self) -> Primary {
        use ReviewStatus::*;
        match self.group {
            Group::Running => Primary::Detail,
            Group::Waiting if self.label == DAILY_CAP => Primary::Detail,
            Group::Waiting => Primary::Review,
            Group::Done | Group::Excluded => Primary::Open,
            // The states `review --force` accepts for the same commit.
            Group::Attention => match self.record.as_ref().map(|r| r.status) {
                Some(Failed | QuotaExceeded | AuthRequired | NeedsHuman | StaleHead | Running) => {
                    Primary::Retry
                }
                _ => Primary::Open,
            },
        }
    }

    pub(super) fn is(&self, repo: &str, number: u64) -> bool {
        self.row.number == number && self.row.repo.eq_ignore_ascii_case(repo)
    }

    fn new(
        cfg: &Config,
        repo: &RepoConfig,
        row: &PrRow,
        data: &StateData,
        live: Option<DateTime<Utc>>,
    ) -> Self {
        let record = current_record(cfg, repo, row, data);
        let (group, label, reason) = classify(cfg, repo, row, record, data, live);
        Self {
            row: row.clone(),
            group,
            label,
            reason,
            record: record.cloned(),
        }
    }
}

/// The record that decides this commit, or none if the engine would review it anew.
fn current_record<'a>(
    cfg: &Config,
    repo: &RepoConfig,
    row: &PrRow,
    data: &'a StateData,
) -> Option<&'a ReviewRecord> {
    let key = StateStore::record_key(&row.repo, row.number, &row.head, &cfg.policy_version);
    let worktree = repo.context_mode == ContextMode::WorktreeReadonly;
    let gated = !repo.deterministic_checks.is_empty();
    data.records.get(&key).filter(|r| {
        (!worktree || r.base_sha.eq_ignore_ascii_case(&row.base))
            && r.status != ReviewStatus::Skipped
            && !(gated
                && r.deterministic_gate_status == GateStatus::Skipped
                && matches!(
                    r.status,
                    ReviewStatus::Passed | ReviewStatus::ChangesRequested
                ))
    })
}

/// Follows the order of `decide_with_runner` in the engine.
fn classify(
    cfg: &Config,
    repo: &RepoConfig,
    row: &PrRow,
    record: Option<&ReviewRecord>,
    data: &StateData,
    live: Option<DateTime<Utc>>,
) -> (Group, &'static str, String) {
    use Group::*;
    let worktree = repo.context_mode == ContextMode::WorktreeReadonly;
    let gated = !repo.deterministic_checks.is_empty();
    if row.draft {
        return (Excluded, "초안", "초안 PR은 리뷰하지 않습니다.".into());
    }
    if row.cross_repo == Some(true) && !repo.allow_fork_prs {
        return (
            Excluded,
            "포크",
            "포크에서 온 PR은 설정(allow_fork_prs)에서 막혀 있습니다.".into(),
        );
    }
    if (row.cross_repo.is_none() && !gated && !repo.allow_fork_prs)
        || (worktree && row.cross_repo != Some(false) && !(gated && row.cross_repo.is_none()))
    {
        return (
            Excluded,
            "출처 미확인",
            "같은 저장소의 PR인지 확인되지 않아 리뷰하지 않습니다.".into(),
        );
    }
    if row.docs_only {
        return (
            Excluded,
            "문서만",
            "문서만 바뀐 PR은 리뷰하지 않습니다.".into(),
        );
    }
    if let Some(r) = record {
        let retry = || {
            if r.retry_count < cfg.max_failure_retries {
                format!(
                    "자동 리뷰가 켜져 있으면 다시 시도합니다 ({}/{}회 사용).",
                    r.retry_count, cfg.max_failure_retries
                )
            } else {
                "자동 재시도를 모두 썼습니다.".into()
            }
        };
        return match r.status {
            ReviewStatus::Running => {
                if live == Some(r.updated_at) {
                    (Running, "리뷰 중", "리뷰어의 판정을 기다립니다.".into())
                } else {
                    (
                        Attention,
                        INTERRUPTED,
                        "리뷰가 끝나기 전에 중단되었습니다. 다시 리뷰할 수 있습니다.".into(),
                    )
                }
            }
            ReviewStatus::Passed => (Done, "통과", "현재 커밋이 교차 리뷰를 통과했습니다.".into()),
            ReviewStatus::ChangesRequested => (
                Attention,
                "변경 요청",
                format!("리뷰어가 {}건을 지적했습니다.", r.findings_count),
            ),
            ReviewStatus::Failed => (Attention, "실패", format!("리뷰 실행 실패. {}", retry())),
            ReviewStatus::QuotaExceeded => (
                Attention,
                "한도 초과",
                format!("리뷰어의 사용 한도를 넘었습니다. {}", retry()),
            ),
            ReviewStatus::AuthRequired => (
                Attention,
                "인증 필요",
                format!("리뷰어 CLI에 로그인해야 합니다. {}", retry()),
            ),
            ReviewStatus::StaleHead => (
                Attention,
                "커밋 변경됨",
                "리뷰하는 동안 PR의 커밋이 바뀌어 결과를 쓰지 않았습니다.".into(),
            ),
            ReviewStatus::SameFamilyBlocked => (
                Attention,
                "리뷰어 없음",
                "구현 모델과 다른 계열의 리뷰어가 없습니다.".into(),
            ),
            ReviewStatus::DeterministicFailed => (
                Attention,
                "검사 실패",
                "모델 호출 전 검사에서 실패했습니다.".into(),
            ),
            ReviewStatus::NeedsHuman => (
                Attention,
                "사람 확인",
                "자동으로 결론을 내지 못해 사람이 확인해야 합니다.".into(),
            ),
            // `current_record` never returns these.
            ReviewStatus::Skipped => (Waiting, "대기", String::new()),
        };
    }
    match row.reviewed.filter(|_| !worktree) {
        Some(Verdict::Pass) => {
            return (
                Done,
                "통과",
                "이 커밋을 통과시킨 교차 리뷰 댓글이 있습니다.".into(),
            );
        }
        Some(Verdict::ChangesRequested) => {
            return (
                Attention,
                "변경 요청",
                "이 커밋에 변경을 요청한 교차 리뷰 댓글이 있습니다.".into(),
            );
        }
        None => {}
    }
    if !row.impl_known && !repo.review_unknown.unwrap_or(cfg.review_unknown) {
        return (
            Attention,
            "모델 미표시",
            if row.impl_label.is_empty() {
                "구현 모델을 찾지 못했습니다. PR 본문에 Implemented-By를 적거나 impl:* 라벨을 붙이세요."
                    .into()
            } else {
                format!(
                    "구현 모델 '{}'을(를) 알 수 없습니다. 설정의 [model_aliases]에 추가하세요.",
                    row.impl_label
                )
            },
        );
    }
    // Only reasons that depend on this computer's reviewers; the rest can be stale.
    let skip = data
        .last_skip_reasons
        .get(&StateStore::skip_reason_key(
            &row.repo, row.number, &row.head,
        ))
        .map(String::as_str);
    match skip {
        Some("no_eligible") => {
            return (
                Attention,
                "리뷰어 없음",
                "설정에 맞는 교차 계열 리뷰어가 없습니다.".into(),
            );
        }
        Some("isolation_unverified") => {
            return (
                Attention,
                "격리 미확인",
                "읽기 전용 격리가 확인된 리뷰어가 없습니다. a2review doctor --smoke로 확인하세요."
                    .into(),
            );
        }
        _ => {}
    }
    let today = StateStore::daily_key(&row.repo);
    let used = |counts: &BTreeMap<String, u32>| counts.get(&today).copied().unwrap_or(0);
    if let Some(cap) = repo.max_reviews_per_day
        && used(&data.daily_invocations).max(used(&data.daily_counts)) >= cap
    {
        return (
            Waiting,
            DAILY_CAP,
            format!("오늘 리뷰 한도({cap}회)를 모두 썼습니다."),
        );
    }
    (
        Waiting,
        "대기",
        "아직 리뷰하지 않은 커밋입니다. 자동 리뷰가 켜져 있으면 다음 점검 때 리뷰합니다.".into(),
    )
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use super::*;

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    pub(in crate::tui) fn row(repo: &str, number: u64) -> PrRow {
        PrRow {
            repo: repo.into(),
            number,
            title: format!("제목 {number}"),
            head: HEAD.into(),
            base: NEXT.into(),
            draft: false,
            cross_repo: Some(false),
            docs_only: false,
            impl_label: "Claude Code".into(),
            impl_known: true,
            reviewed: None,
            reviewers: vec!["codex-cli (m)".into()],
        }
    }

    pub(in crate::tui) fn card(repo: &str, number: u64, group: Group) -> Card {
        Card {
            row: row(repo, number),
            group,
            label: "실패",
            reason: "리뷰 실행 실패.".into(),
            record: None,
        }
    }

    fn config(extra: &str) -> Config {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, format!("[[repos]]\nrepo = \"demo/one\"\n{extra}")).unwrap();
        Config::load(&path).unwrap()
    }

    fn record(status: ReviewStatus, now: DateTime<Utc>) -> ReviewRecord {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1, "repo": "demo/one", "pr_number": 7, "head_sha": HEAD,
            "policy_version": "v1", "base_sha": NEXT, "impl_families": [], "impl_label": "",
            "reviewer_id": "codex", "reviewer_family": null, "reviewer_model": "m",
            "status": status, "verdict": null, "message": "", "updated_at": now,
        }))
        .unwrap()
    }

    fn sort_with(
        cfg: &Config,
        row: &PrRow,
        record: Option<ReviewRecord>,
        alive: bool,
    ) -> (Group, &'static str) {
        let live = record.as_ref().filter(|_| alive).map(|r| r.updated_at);
        let mut data = StateData::default();
        if let Some(r) = record {
            data.records
                .insert(StateStore::record_key("demo/one", 7, HEAD, "v1"), r);
        }
        // Left over from when the PR was a draft; the commit is the same.
        data.last_skip_reasons.insert(
            StateStore::skip_reason_key("demo/one", 7, HEAD),
            "draft".into(),
        );
        let card = Card::new(cfg, &cfg.repos[0], row, &data, live);
        (card.group, card.label)
    }

    fn sort(cfg: &Config, row: &PrRow, record: Option<ReviewRecord>) -> (Group, &'static str) {
        sort_with(cfg, row, record, true)
    }

    #[test]
    fn live_pr_facts_decide_before_and_after_a_record() {
        let cfg = config("");
        let now = Utc::now();
        let pr = row("demo/one", 7);
        assert_eq!(sort(&cfg, &pr, None), (Group::Waiting, "대기"));
        for (change, label) in [
            (
                PrRow {
                    draft: true,
                    ..pr.clone()
                },
                "초안",
            ),
            (
                PrRow {
                    docs_only: true,
                    ..pr.clone()
                },
                "문서만",
            ),
            (
                PrRow {
                    cross_repo: Some(true),
                    ..pr.clone()
                },
                "포크",
            ),
            (
                PrRow {
                    cross_repo: None,
                    ..pr.clone()
                },
                "출처 미확인",
            ),
        ] {
            assert_eq!(sort(&cfg, &change, None), (Group::Excluded, label));
        }
        let unknown = PrRow {
            impl_known: false,
            ..pr.clone()
        };
        assert_eq!(sort(&cfg, &unknown, None).0, Group::Attention);
        let reviewed = PrRow {
            reviewed: Some(Verdict::Pass),
            ..pr.clone()
        };
        assert_eq!(sort(&cfg, &reviewed, None).0, Group::Done);

        use ReviewStatus::*;
        for (status, group) in [
            (Passed, Group::Done),
            (Running, Group::Running),
            (Skipped, Group::Waiting),
            (ChangesRequested, Group::Attention),
            (Failed, Group::Attention),
            (QuotaExceeded, Group::Attention),
            (AuthRequired, Group::Attention),
            (StaleHead, Group::Attention),
            (SameFamilyBlocked, Group::Attention),
            (DeterministicFailed, Group::Attention),
            (NeedsHuman, Group::Attention),
        ] {
            assert_eq!(
                sort(&cfg, &pr, Some(record(status, now))).0,
                group,
                "{status:?}"
            );
        }
        // A new commit has no record yet.
        let pushed = PrRow {
            head: NEXT.into(),
            ..pr.clone()
        };
        assert_eq!(
            sort(&cfg, &pushed, Some(record(Passed, now))).0,
            Group::Waiting
        );
        // A killed review leaves its record running; nobody holds the lock.
        assert_eq!(
            sort_with(&cfg, &pr, Some(record(Running, now)), false),
            (Group::Attention, "중단됨")
        );
    }

    #[test]
    fn worktree_policy_ignores_records_the_engine_would_redo() {
        let cfg = config(
            "local_path = \"/tmp\"\ncontext_mode = \"worktree-readonly\"\ndeterministic_checks = [\"diff-whitespace\"]\n",
        );
        let now = Utc::now();
        let pr = row("demo/one", 7);
        let ungated = record(ReviewStatus::Passed, now);
        assert_eq!(sort(&cfg, &pr, Some(ungated.clone())).0, Group::Waiting);
        let gated = ReviewRecord {
            deterministic_gate_status: GateStatus::Pass,
            ..ungated
        };
        assert_eq!(sort(&cfg, &pr, Some(gated.clone())).0, Group::Done);
        let rebased = PrRow {
            base: HEAD.into(),
            ..pr.clone()
        };
        assert_eq!(sort(&cfg, &rebased, Some(gated)).0, Group::Waiting);
        // An ungated comment never stands in for the gate.
        let reviewed = PrRow {
            reviewed: Some(Verdict::Pass),
            ..pr
        };
        assert_eq!(sort(&cfg, &reviewed, None).0, Group::Waiting);
    }

    fn feed(board: &mut Board, lines: &[String]) {
        for line in lines {
            board.line(line);
        }
    }

    #[test]
    fn only_the_latest_running_record_is_the_live_review() {
        let cfg = config("");
        let mut board = Board::default();
        let mut data = StateData::default();
        for (number, age) in [(7, 600), (8, 0)] {
            let pr = PrRow {
                head: format!("{number}").repeat(40),
                ..row("demo/one", number)
            };
            let mut r = record(
                ReviewStatus::Running,
                Utc::now() - chrono::Duration::seconds(age),
            );
            r.pr_number = number;
            r.head_sha = pr.head.clone();
            let key = StateStore::record_key(&pr.repo, number, &pr.head, &cfg.policy_version);
            data.records.insert(key, r);
            board.rows.entry(pr.repo.clone()).or_default().push(pr);
        }
        let labels = |alive| -> Vec<_> {
            let cards = board.cards(&cfg, &data, alive);
            cards.iter().map(|c| (c.row.number, c.label)).collect()
        };
        assert_eq!(labels(true), [(7, INTERRUPTED), (8, "리뷰 중")]);
        assert_eq!(labels(false), [(8, INTERRUPTED), (7, INTERRUPTED)]);
    }

    #[test]
    fn enter_retries_only_what_a_forced_review_accepts() {
        use ReviewStatus::*;
        for (status, group, primary) in [
            (Failed, Group::Attention, Primary::Retry),
            (NeedsHuman, Group::Attention, Primary::Retry),
            (Running, Group::Attention, Primary::Retry),
            (Running, Group::Running, Primary::Detail),
            (ChangesRequested, Group::Attention, Primary::Open),
            (DeterministicFailed, Group::Attention, Primary::Open),
            (SameFamilyBlocked, Group::Attention, Primary::Open),
            (Passed, Group::Done, Primary::Open),
        ] {
            let mut card = card("demo/one", 7, group);
            card.record = Some(record(status, Utc::now()));
            assert_eq!(card.primary(), primary, "{status:?}");
        }
        let mut waiting = card("demo/one", 7, Group::Waiting);
        assert_eq!(waiting.primary(), Primary::Review);
        waiting.label = DAILY_CAP;
        assert_eq!(waiting.primary(), Primary::Detail);
    }

    fn line(repo: &str, number: u64) -> String {
        let r = row(repo, number);
        let wire: Wire = (
            r.repo,
            r.number,
            "a\u{1b}]0;x\u{7}\u{202e}b".into(),
            r.head,
            r.base,
            r.draft,
            r.cross_repo,
            r.docs_only,
            r.impl_label,
            r.impl_known,
            r.reviewed,
            r.reviewers,
        );
        serde_json::json!(wire).to_string()
    }

    fn end(repo: &str, error: Option<&str>) -> String {
        serde_json::json!((repo, error, false)).to_string()
    }

    #[test]
    fn a_failed_repository_keeps_its_rows_while_others_update() {
        let mut board = Board::default();
        let first = [
            line("demo/one", 1),
            line("demo/one", 2),
            end("demo/one", None),
            line("demo/two", 3),
            end("demo/two", None),
            "null".into(),
        ];
        feed(&mut board, &first);
        assert_eq!(board.rows["demo/one"].len(), 2);
        let title = &board.rows["demo/one"][0].title;
        assert!(
            !title.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{title:?}"
        );

        let second = [
            end("demo/one", Some("offline")),
            line("demo/two", 4),
            end("demo/two", None),
        ];
        feed(&mut board, &second);
        assert_eq!(board.rows["demo/one"].len(), 2);
        assert_eq!(board.errors["demo/one"], "offline");
        assert_eq!(board.rows["demo/two"][0].number, 4);

        // A crash before the end marker changes nothing.
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf '%s\\n' \"$0\"; exit 3", &line("demo/two", 5)]);
        let mut refresh = Refresh::spawn(cmd).unwrap();
        let result = loop {
            if let Some(result) = refresh.poll(&mut board) {
                break result;
            }
            assert!(refresh.started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(result.is_err());
        assert_eq!(board.rows["demo/two"][0].number, 4);
        feed(&mut board, &[end("demo/one", None)]);
        assert!(board.errors.is_empty() && board.rows["demo/one"].is_empty());
    }

    #[test]
    fn the_longest_row_fits_the_capture_line_limit() {
        let pr: PrInfo = serde_json::from_value(serde_json::json!({
            "number": u64::MAX, "title": "\"😀".repeat(500), "headRefOid": HEAD,
            "body": format!("Implemented-By: {}", "\"가".repeat(500)),
        }))
        .unwrap();
        let mut cfg = config("");
        cfg.reviewers = (0..3)
            .map(|i| {
                serde_json::from_value(serde_json::json!({
                    "id": format!("r{i}"), "adapter": "custom", "family": "gpt",
                    "model": "\"가".repeat(100), "enabled": true,
                }))
                .unwrap()
            })
            .collect();
        let repo = RepoConfig {
            repo: "r".repeat(140),
            ..cfg.repos[0].clone()
        };
        let line = serde_json::json!(wire(&cfg, &repo, &["r0", "r1", "r2"], &pr)).to_string();
        assert!(line.len() < 4096, "{}", line.len());
        assert_eq!(serde_json::from_str::<Wire>(&line).unwrap().11.len(), 3);
    }
}
