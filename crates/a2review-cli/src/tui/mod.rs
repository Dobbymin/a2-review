//! Full-screen UI. Every action here is also an explicit subcommand.
mod foreground;
mod probe;
mod prs;
pub(crate) use probe::Probe;
use probe::{After, Pending};
mod state;
#[cfg(all(test, unix))]
mod terminal_tests;
mod widgets;

use crate::{
    menu, repos,
    stream::{Capture, ShutdownSignals, shutdown_requested},
};
use a2review_core::{
    config::{Config, set_repo_enabled, set_reviewer_enabled},
    daemon::{daemon_is_active, daemon_status, install_daemon, uninstall_daemon},
    doctor::{CheckSeverity, check_reviewer},
    engine::read_heartbeat,
    events::{EventFilter, read_events},
    github::{AuthStatus, GhClient},
    model::ReviewStatus,
    store::{ProcessLock, StateStore},
};
use chrono::Local;
use crossterm::{
    cursor::{Hide, Show},
    event::{self, DisableMouseCapture, EnableMouseCapture, Event},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use prs::Primary;
use ratatui::{Terminal, backend::CrosstermBackend};
use state::{Action, Confirm, MENU, Reviewer, State, View};
use std::{
    io::{self, IsTerminal, Stdout},
    panic,
    path::Path,
    process::{Command, ExitCode, ExitStatus},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
pub(crate) use widgets::layout::short_daemon;

pub(crate) fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && std::env::var_os("CI").is_none()
        && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"))
}

static SCREEN_OWNED: AtomicBool = AtomicBool::new(false);

fn restore_screen() -> io::Result<()> {
    if !SCREEN_OWNED.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    // Attempt every restoration even if the tty hung up partway through.
    let raw = terminal::disable_raw_mode();
    let mouse = execute!(io::stdout(), DisableMouseCapture);
    let alt = execute!(io::stdout(), LeaveAlternateScreen);
    let cursor = execute!(io::stdout(), Show);
    raw.and(mouse).and(alt).and(cursor)
}

fn install_panic_hook() {
    let original_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let _ = restore_screen();
        original_hook(info);
    }));
}

struct Screen(Option<Terminal<CrosstermBackend<Stdout>>>);
impl Screen {
    fn enter(&mut self, mouse: bool) -> io::Result<()> {
        SCREEN_OWNED.store(true, Ordering::SeqCst);
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        if mouse {
            execute!(io::stdout(), EnableMouseCapture)?;
        }
        let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        term.clear()?;
        self.0 = Some(term);
        Ok(())
    }
    fn leave(&mut self) -> io::Result<()> {
        drop(self.0.take());
        restore_screen()
    }
    fn suspend_tui(&mut self, path: &Path, action: Dialog, mouse: bool) -> Result<(), String> {
        self.leave().map_err(err)?;
        let mut cmd = Command::new(std::env::current_exe().map_err(err)?);
        cmd.arg("--config")
            .arg(path)
            .arg("tui-dialog")
            .arg(match action {
                Dialog::Onboard => "onboard",
                Dialog::Repos => "repos",
                Dialog::Auth => "auth",
            });
        let outcome = foreground::run(cmd);
        // An abruptly killed dialog may not have restored the cursor.
        execute!(io::stdout(), Show).map_err(err)?;
        if !shutdown_requested() {
            self.enter(mouse).map_err(err)?;
        }
        match outcome {
            Ok(status) if status.success() || interrupted(status) => Ok(()),
            Ok(status) => Err(format!("대화 작업이 완료되지 않았습니다 ({status}).")),
            Err(e) => Err(e.to_string()),
        }
    }
}
/// Ctrl+C in a dialog cancels it; dialoguer raises SIGINT on that key.
fn interrupted(status: ExitStatus) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGINT)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Dialog {
    Onboard,
    Repos,
    Auth,
}

pub(crate) fn dialog(path: &Path, action: Dialog) -> Result<(), String> {
    let config = Config::load_optional(path).map_err(err)?;
    let gh = menu::gh_for(config.as_ref());
    match action {
        Dialog::Repos if config.is_some() => return repos::manage(path),
        Dialog::Repos => return repos::add_interactively(path, &gh),
        Dialog::Auth => {
            let auth = gh.auth_status().map_err(err)?;
            if !menu::auth_menu(&gh, Some(&auth))? {
                return Ok(());
            }
        }
        Dialog::Onboard => {
            if matches!(gh.auth_status().map_err(err)?, AuthStatus::LoggedOut)
                && !menu::offer_login(&gh)?
            {
                return Ok(());
            }
        }
    }
    if config.is_none() && matches!(gh.auth_status().map_err(err)?, AuthStatus::LoggedIn(_)) {
        println!("첫 설정: 연결할 저장소를 선택하세요.");
        repos::add_interactively(path, &gh)?;
    }
    Ok(())
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// How often the PR list is read from GitHub while the dashboard is open.
const PR_REFRESH: Duration = Duration::from_secs(60);
/// Events kept for the log view and the selected PR's history.
const EVENTS: usize = 2000;

struct Dashboard<'a> {
    path: &'a Path,
    state: State,
    capture: Option<Capture>,
    updater: Option<Capture>,
    rejected_update: Option<String>,
    /// The running review only previews: no model, no comment.
    preview: bool,
    /// The PR of the running review, as `owner/repo#1`.
    target: String,
    /// Last diagnostic of the running review, shown if it fails.
    capture_error: String,
    pending: Option<Pending>,
    /// Reviewer check for the settings screen, beside any other job.
    checking: Option<Pending>,
    onboard: bool,
    board: prs::Board,
    refresh: Option<prs::Refresh>,
    refresh_due: Instant,
    /// Failures of browsers opened with `o`.
    opened: Option<mpsc::Receiver<String>>,
    /// Last review-state error, so the 2 s reload reports it once.
    store_error: String,
}

impl<'a> Dashboard<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            state: State::default(),
            capture: None,
            updater: None,
            rejected_update: None,
            preview: false,
            target: String::new(),
            capture_error: String::new(),
            pending: None,
            checking: None,
            onboard: false,
            board: prs::Board::default(),
            refresh: None,
            refresh_due: Instant::now(),
            opened: None,
            store_error: String::new(),
        }
    }
    fn message(&mut self, msg: &str) {
        self.state.status = state::clean(msg);
        self.state.push_line(msg);
    }
    /// Why nothing new may start right now.
    fn blocked(&self, binary: &crate::update_runtime::RunningBinary) -> Result<(), String> {
        if self.updater.is_some() {
            return Err("업데이트가 끝난 뒤 다시 시도하세요.".into());
        }
        if binary.replaced() {
            return Err("설치된 버전이 바뀌었습니다. 대시보드가 다시 열린 뒤 실행하세요.".into());
        }
        // Replacing a pending job would kill it halfway.
        if self.job_pending() {
            return Err("이전 작업이 끝난 뒤 다시 시도하세요.".into());
        }
        Ok(())
    }

    fn job_pending(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| !matches!(p.after, After::Inspect(_)))
    }

    /// Enter on the selected PR. Reviews only open a question here.
    fn primary(&mut self, binary: &crate::update_runtime::RunningBinary) -> Result<(), String> {
        let Some(card) = self.state.selected() else {
            return Ok(());
        };
        let retry = match card.primary() {
            Primary::Open => return self.open_pr(),
            Primary::Detail => {
                self.state.view = View::Detail;
                return Ok(());
            }
            Primary::Review => false,
            Primary::Retry => true,
        };
        let row = card.row.clone();
        self.review_blocked(binary)?;
        if row.reviewers.is_empty() {
            return Err("실행할 수 있는 리뷰어가 없습니다. a2review doctor로 확인하세요.".into());
        }
        self.state.confirm = Some(Confirm::Review {
            repo: row.repo,
            number: row.number,
            title: row.title,
            reviewers: row.reviewers,
            retry,
        });
        Ok(())
    }

    fn review_blocked(&self, binary: &crate::update_runtime::RunningBinary) -> Result<(), String> {
        self.blocked(binary)?;
        if self.capture.is_some() {
            return Err("다른 리뷰가 진행 중입니다. 끝난 뒤 다시 실행하세요.".into());
        }
        match self.state.reviewing() {
            Some(card) => Err(format!(
                "다른 리뷰가 진행 중입니다 ({}#{}). 끝난 뒤 다시 실행하세요.",
                card.row.repo, card.row.number
            )),
            None => Ok(()),
        }
    }

    fn ask_auto_review(
        &mut self,
        binary: &crate::update_runtime::RunningBinary,
    ) -> Result<(), String> {
        // The daemon is independent of a review running in this dashboard.
        self.blocked(binary)?;
        self.state.confirm = Some(match widgets::layout::daemon_on(&self.state.daemon) {
            Some(true) => Confirm::AutoOff,
            Some(false) => {
                let repos = self.state.repos.iter().filter(|(_, on)| *on).count();
                if repos == 0 {
                    return Err("켜진 저장소가 없습니다. , 를 누르고 저장소를 켜세요.".into());
                }
                let secs = Config::load_optional(self.path)
                    .map_err(err)?
                    .map_or(60, |c| c.poll_interval_secs.max(15));
                Confirm::AutoOn {
                    repos,
                    interval: format!("{secs}초"),
                }
            }
            None => {
                return Err(
                    "자동 리뷰 상태를 확인하지 못했습니다. r을 눌러 다시 확인하세요.".into(),
                );
            }
        });
        Ok(())
    }

    /// The question was answered; true quits the dashboard.
    fn accept(
        &mut self,
        preview: bool,
        binary: &crate::update_runtime::RunningBinary,
    ) -> Result<bool, String> {
        match self.state.confirm.take() {
            Some(Confirm::Review {
                repo,
                number,
                retry,
                ..
            }) => {
                // Another review may have started while the question was open.
                self.reload();
                self.review_blocked(binary)?;
                self.capture = Some(Capture::start_review(
                    self.path, &repo, number, retry, preview,
                )?);
                self.preview = preview;
                self.target = format!("{repo}#{number}");
                self.capture_error.clear();
                self.state.view = View::Board;
                self.state.show_output = true;
                self.message(&format!(
                    "{repo}#{number} {}",
                    if preview {
                        "미리보기를 시작합니다."
                    } else {
                        "리뷰를 시작합니다."
                    }
                ));
            }
            Some(question @ (Confirm::AutoOn { .. } | Confirm::AutoOff)) => {
                self.blocked(binary)?;
                self.set_daemon(question != Confirm::AutoOff)?;
            }
            Some(Confirm::Stop(_)) => self.stop_review(),
            Some(Confirm::Quit(_)) => return Ok(true),
            None => {}
        }
        Ok(false)
    }

    fn set_daemon(&mut self, on: bool) -> Result<(), String> {
        let probe = if on {
            Probe::EnsureDaemon
        } else {
            Probe::StopDaemon
        };
        self.pending = Some(Pending::start(self.path, probe, After::Daemon(on))?);
        self.message(if on {
            "자동 리뷰를 켜는 중입니다."
        } else {
            "자동 리뷰를 끄는 중입니다."
        });
        Ok(())
    }

    fn stop_review(&mut self) {
        if self.capture.take().is_some() {
            self.message("리뷰를 중단했습니다.");
            self.reload();
            self.refresh_now();
        }
    }

    /// A review that calls a model; stopping it loses the result.
    fn reviewing_here(&self) -> bool {
        self.capture.is_some() && !self.preview
    }

    fn repos(&mut self, cfg: Option<&Config>) {
        self.state.repos = cfg
            .into_iter()
            .flat_map(|c| &c.repos)
            .map(|r| (r.repo.clone(), r.enabled))
            .collect();
        self.state.reviewers = cfg
            .into_iter()
            .flat_map(|c| &c.reviewers)
            .map(|r| Reviewer {
                id: r.id.clone(),
                model: r.model.clone(),
                family: r.family.to_string(),
                enabled: r.enabled,
            })
            .collect();
    }
    /// Local files only: review state, events and the last poll time.
    fn reload(&mut self) {
        let Ok(cfg) = Config::load_optional(self.path) else {
            return;
        };
        self.repos(cfg.as_ref());
        let Some(cfg) = cfg else {
            self.state.set_cards(Vec::new());
            return;
        };
        if let Some(hb) = read_heartbeat(&cfg.state_dir) {
            let ts = hb.updated_at.with_timezone(&Local).format("%H:%M");
            self.state.heartbeat = format!("마지막 점검 {ts}");
        }
        if let Ok(events) = read_events(
            &cfg.state_dir,
            &EventFilter {
                limit: EVENTS,
                ..EventFilter::default()
            },
        ) {
            self.state.events = events;
        }
        match load_reviews(&cfg.state_dir) {
            Ok((store, alive)) => {
                self.store_error.clear();
                let cards = self.board.cards(&cfg, &store.data, alive);
                self.state.set_cards(cards);
            }
            Err(e) => {
                let error = format!("리뷰 기록을 읽지 못했습니다: {e}");
                if self.store_error != error {
                    self.message(&error);
                    self.store_error = error;
                }
            }
        }
        let enabled = |repo: &String| cfg.repos.iter().any(|r| r.enabled && r.repo == *repo);
        let failed = self.board.errors.keys().filter(|r| enabled(r)).count();
        self.state.refresh_failed = failed > 0;
        self.state.warning = if failed > 0 {
            format!("저장소 {failed}개 조회 실패 (l 기록)")
        } else if self.board.truncated.iter().any(enabled) {
            format!(
                "저장소당 최근 {}개까지 표시",
                a2review_core::github::OPEN_PR_LIMIT
            )
        } else {
            String::new()
        };
        self.state.updated = self
            .board
            .updated
            .map(|t| t.format("%H:%M").to_string())
            .unwrap_or_default();
    }

    fn poll_refresh(&mut self) -> bool {
        if self.refresh.is_none() && Instant::now() >= self.refresh_due {
            self.refresh_due = Instant::now() + PR_REFRESH;
            if !self.state.repos.iter().any(|(_, enabled)| *enabled) {
                return false;
            }
            match prs::Refresh::start(self.path) {
                Ok(refresh) => self.refresh = Some(refresh),
                Err(e) => self.message(&e),
            }
            self.state.refreshing = self.refresh.is_some();
            return true;
        }
        let Some(refresh) = &mut self.refresh else {
            return false;
        };
        // Repositories finish one by one, so compare on every poll.
        let known = self.board.errors.clone();
        let result = refresh.poll(&mut self.board);
        let mut changed = false;
        for (repo, error) in &self.board.errors {
            if known.get(repo) != Some(error) {
                self.state.push_line(&format!("{repo}: {error}"));
                changed = true;
            }
        }
        let Some(result) = result else {
            return changed;
        };
        self.refresh = None;
        self.state.refreshing = false;
        if let Err(e) = result {
            self.message(&e);
        }
        self.reload();
        true
    }

    /// Restart a refresh already in flight: it may have read the old config.
    fn refresh_now(&mut self) {
        self.refresh = None;
        self.refresh_due = Instant::now();
    }

    fn open_pr(&mut self) -> Result<(), String> {
        let Some(card) = self.state.selected() else {
            return Ok(());
        };
        let (repo, number) = (card.row.repo.clone(), card.row.number);
        let bin = Config::load_optional(self.path)
            .map_err(err)?
            .map_or_else(|| "gh".into(), |c| c.gh_bin);
        let (send, receive) = mpsc::channel();
        // Some browsers keep the helper alive, so never wait for it here.
        std::thread::spawn(move || {
            if let Err(e) = GhClient::new(bin).open_pr(&repo, number) {
                let _ = send.send(format!("GitHub를 열지 못했습니다: {e}"));
            }
        });
        self.opened = Some(receive);
        Ok(())
    }

    fn poll_opened(&mut self) -> bool {
        match self.opened.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(error)) => {
                self.message(&error);
                true
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.opened = None;
                false
            }
            _ => false,
        }
    }

    /// A menu job is starting or running; the account summary does not count.
    fn busy(&self) -> bool {
        self.capture.is_some() || self.updater.is_some() || self.job_pending()
    }

    fn show_output(&mut self) {
        self.state.view = View::Board;
        self.state.show_output = true;
    }

    fn refresh(&mut self, first: bool) -> Result<(), String> {
        Config::load_optional(self.path).map_err(err)?;
        self.reload();
        self.refresh_now();
        self.pending = Some(Pending::start(
            self.path,
            Probe::Inspect,
            After::Inspect(first),
        )?);
        Ok(())
    }

    fn check_reviewers(&mut self) {
        match Pending::start(self.path, Probe::Reviewers, After::Reviewers) {
            Ok(pending) => self.checking = Some(pending),
            Err(e) => self.message(&e),
        }
        self.state.checking_reviewers = self.checking.is_some();
    }

    fn poll_reviewers(&mut self) -> bool {
        let Some(done) = self.checking.as_mut().and_then(Pending::poll) else {
            return false;
        };
        self.checking = None;
        self.state.checking_reviewers = false;
        type Checks = Vec<(String, CheckSeverity, String)>;
        match done.and_then(|value| serde_json::from_value::<Checks>(value).map_err(err)) {
            Ok(checks) => {
                self.state.reviewer_checks = checks
                    .into_iter()
                    .map(|(id, status, detail)| (id, (status, detail)))
                    .collect();
            }
            Err(e) => self.message(&format!("리뷰어 상태를 확인하지 못했습니다: {e}")),
        }
        true
    }

    fn poll_probe(&mut self) -> bool {
        let Some(done) = self.pending.as_mut().and_then(Pending::poll) else {
            return false;
        };
        let after = self
            .pending
            .take()
            .expect("observed a pending result")
            .after;
        let result = done.and_then(|value| {
            match after {
                After::Inspect(first) => {
                    let (account, daemon, offer): (String, String, bool) =
                        serde_json::from_value(value).map_err(err)?;
                    self.state.account = account;
                    self.state.daemon = daemon;
                    self.onboard = first && offer;
                }
                After::Reviewers => {}
                After::Daemon(on) => {
                    if let Some(detail) = value.as_str() {
                        self.state.push_line(detail);
                    }
                    self.message(if on {
                        "자동 리뷰를 켰습니다. 대시보드를 닫아도 계속 실행됩니다."
                    } else {
                        "자동 리뷰를 껐습니다."
                    });
                    self.refresh(false)?;
                }
            }
            Ok(())
        });
        if let Err(error) = result {
            self.message(&error);
        }
        true
    }
    fn poll(&mut self) -> bool {
        let Some(capture) = &mut self.capture else {
            return false;
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let result = capture.poll(&mut stdout, &mut stderr);
        let changed = !stdout.is_empty() || !stderr.is_empty() || !matches!(result, Ok(false));
        if let Some(error) = stderr.last() {
            self.capture_error = error.trim_start_matches("error: ").to_owned();
        }
        for line in stdout.into_iter().chain(stderr) {
            self.state.push_line(&line);
        }
        match result {
            Ok(false) => {}
            done => {
                self.capture = None;
                if matches!(
                    self.state.confirm,
                    Some(Confirm::Stop(_) | Confirm::Quit(_))
                ) {
                    self.state.confirm = None;
                }
                self.reload();
                self.refresh_now();
                let status = match done {
                    Ok(_) if self.preview => {
                        "미리보기가 끝났습니다. 모델을 부르거나 댓글을 남기지 않았습니다.".into()
                    }
                    Ok(_) => "리뷰 실행이 끝났습니다. 결과는 PR 상세에서 확인하세요.".into(),
                    Err(error) if self.capture_error.is_empty() => error,
                    Err(_) => std::mem::take(&mut self.capture_error),
                };
                if self.updater.is_some() || self.rejected_update.is_some() {
                    // Do not obscure the update outcome.
                    self.state.push_line(&status);
                } else {
                    self.message(&status);
                }
            }
        }
        changed
    }
    fn toggle(&mut self) -> Result<(), String> {
        let index = self.state.menu_index - MENU.len();
        if let Some((slug, enabled)) = self.state.repos.get(index) {
            set_repo_enabled(self.path, slug, !enabled).map_err(err)?;
        } else if let Some(r) = self.state.reviewers.get(index - self.state.repos.len()) {
            set_reviewer_enabled(self.path, &r.id, !r.enabled).map_err(err)?;
            self.check_reviewers();
        }
        self.reload();
        self.refresh_now();
        Ok(())
    }
    fn poll_update(&mut self) -> bool {
        let Some(updater) = &mut self.updater else {
            return false;
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let result = updater.poll(&mut stdout, &mut stderr);
        let changed = !stdout.is_empty() || !stderr.is_empty() || !matches!(result, Ok(false));
        for line in stdout.into_iter().chain(stderr) {
            if let Some(generation) =
                line.strip_prefix(crate::update_runtime::REJECTED_UPDATE_PREFIX)
                && let Some((device, inode)) = generation.split_once(':')
                && device.parse::<u64>().is_ok()
                && inode.parse::<u64>().is_ok()
            {
                self.rejected_update = Some(generation.into());
            } else {
                self.message(&line);
            }
        }
        if !matches!(result, Ok(false)) {
            self.updater = None;
            if let Err(error) = result {
                let detail = self.state.status.trim();
                if detail.is_empty() || detail == "업데이트를 확인합니다." {
                    self.message(&format!("업데이트 실패: {error}"));
                } else {
                    self.message(&format!("업데이트 실패: {detail}"));
                }
            }
        }
        changed
    }
    fn menu(&mut self, screen: &mut Screen) -> Result<(), String> {
        if self.state.menu_index >= MENU.len() {
            return self.toggle();
        }
        if self.updater.is_some() {
            return Err("업데이트가 끝난 뒤 다시 시도하세요.".into());
        }
        let i = self.state.menu_index;
        if (self.capture.is_some() && i != state::MENU_UPDATE) || self.job_pending() {
            return Err("실행 중입니다. 끝난 뒤 다시 시도하세요.".into());
        }
        // Explicit actions supersede the read-only background summary.
        self.pending = None;
        self.onboard = false;
        let dialog = match i {
            state::MENU_REPOS => Dialog::Repos,
            state::MENU_AUTH => Dialog::Auth,
            _ => {
                self.updater = Some(Capture::start_update(self.path)?);
                self.show_output();
                self.message("업데이트를 확인합니다.");
                return Ok(());
            }
        };
        let res = screen.suspend_tui(self.path, dialog, self.state.mouse);
        if !shutdown_requested() {
            self.refresh(false)?;
        }
        res
    }
}

/// Wait for input and report a closed terminal. crossterm never returns from
/// reading one, so it must not be asked to wait.
#[cfg(unix)]
fn input_closed(wait: Duration) -> bool {
    let mut input = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized descriptor entry that outlives the call.
    let ready = unsafe { libc::poll(&mut input, 1, wait.as_millis() as libc::c_int) };
    ready > 0 && input.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

#[cfg(not(unix))]
fn input_closed(wait: Duration) -> bool {
    let _ = event::poll(wait);
    false
}

/// The review state and whether a review marked running really is.
fn load_reviews(state_dir: &Path) -> a2review_core::Result<(StateStore, bool)> {
    let running = |store: &StateStore| {
        store
            .data
            .records
            .values()
            .any(|r| r.status == ReviewStatus::Running)
    };
    let store = StateStore::load(state_dir)?;
    if !running(&store) {
        return Ok((store, true));
    }
    // A live review holds this lock, so taking it proves an interruption.
    let alive = ProcessLock::try_acquire(&state_dir.join("a2review.lock"))?.is_none();
    if alive {
        return Ok((store, true));
    }
    // It may have finished between the two reads.
    Ok((StateStore::load(state_dir)?, false))
}

pub(crate) fn run(path: &Path) -> Result<ExitCode, String> {
    // Signals re-raise on drop, *after* the child and terminal scopes have ended.
    let _signals = ShutdownSignals::install_tui().map_err(err)?;
    install_panic_hook();
    let mut screen = Screen(None);
    let mut app = Dashboard::new(path);
    let binary = crate::update_runtime::RunningBinary::capture();
    let color = std::env::var_os("NO_COLOR").is_none();
    app.refresh(true)?;
    if shutdown_requested() {
        return Ok(ExitCode::SUCCESS);
    }
    screen.enter(app.state.mouse).map_err(err)?;
    if std::env::var_os("A2REVIEW_RESUME_STREAM").is_some_and(|v| v == "watch") {
        // Set by dashboards up to 0.1.4 when an update interrupts their watch.
        app.message("이 버전에는 Foreground Watch가 없습니다. a를 눌러 자동 리뷰를 켜세요.");
    }
    let mut draw = true;
    let mut last_reload = Instant::now();
    while !shutdown_requested() {
        draw |= app.poll_probe();
        draw |= app.poll_reviewers();
        draw |= app.poll_update();
        if let Some(replacement) = binary.replacement_generation()
            && app.rejected_update.as_deref() != Some(&replacement)
            && binary.ready_replacement()
            && app.pending.is_none()
            && app.updater.is_none()
            && app.capture.is_none()
        {
            drop(app);
            screen.leave().map_err(err)?;
            return binary.relaunch();
        }
        draw |= app.poll();
        draw |= app.poll_refresh();
        draw |= app.poll_opened();
        if last_reload.elapsed() >= Duration::from_secs(2) {
            app.reload();
            last_reload = Instant::now();
            draw = true;
        }
        app.state.running = app.busy();
        if draw {
            let terminal = screen.0.as_mut().ok_or("대시보드 복구 실패")?;
            terminal
                .draw(|f| widgets::layout::render(f, &mut app.state, color))
                .map_err(err)?;
            draw = false;
        }
        if std::mem::take(&mut app.onboard) {
            let result = screen.suspend_tui(path, Dialog::Onboard, app.state.mouse);
            if shutdown_requested() {
                break;
            }
            if let Err(e) = result {
                app.message(&e);
            }
            app.refresh(false)?;
            draw = true;
            continue;
        }
        if input_closed(Duration::ZERO) {
            break;
        }
        match event::poll(Duration::ZERO) {
            Ok(true) => {}
            Ok(false) => {
                if input_closed(Duration::from_millis(40)) {
                    break;
                }
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
        let input = match event::read() {
            Ok(input) => input,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        let settings = app.state.view == View::Menu;
        let action = match input {
            Event::Key(key) => app.state.key(key),
            Event::Mouse(mouse) => app.state.click(mouse),
            Event::Resize(_, _) => Action::None,
            _ => continue,
        };
        draw = true;
        if app.state.view == View::Menu && (!settings || action == Action::Refresh) {
            app.check_reviewers();
        }
        match action {
            Action::Quit | Action::Stop if app.updater.is_some() => {
                app.message("업데이트가 끝날 때까지 기다려 주세요.");
            }
            // Leaving would kill the switch halfway.
            Action::Quit if app.job_pending() => {
                app.message("자동 리뷰 전환이 끝날 때까지 기다려 주세요.");
            }
            Action::Quit if app.reviewing_here() => {
                app.state.confirm = Some(Confirm::Quit(app.target.clone()));
            }
            Action::Quit => break,
            Action::Stop if app.reviewing_here() => {
                app.state.confirm = Some(Confirm::Stop(app.target.clone()));
            }
            Action::Stop => app.stop_review(),
            Action::Primary => {
                if let Err(e) = app.primary(&binary) {
                    app.message(&e);
                }
            }
            Action::AutoReview => {
                if let Err(e) = app.ask_auto_review(&binary) {
                    app.message(&e);
                }
            }
            Action::Accept | Action::Preview => {
                match app.accept(action == Action::Preview, &binary) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(e) => app.message(&e),
                }
            }
            Action::ToggleMouse if app.state.mouse => {
                execute!(io::stdout(), EnableMouseCapture).map_err(err)?
            }
            Action::ToggleMouse => execute!(io::stdout(), DisableMouseCapture).map_err(err)?,
            Action::Activate => {
                let result = app.menu(&mut screen);
                if let Err(e) = result {
                    app.message(&e);
                }
            }
            Action::Refresh => {
                app.reload();
                app.refresh_now();
                // Also rereads the account and the daemon, unless one is changing.
                if app.pending.is_none()
                    && let Err(e) = app.refresh(false)
                {
                    app.message(&e);
                }
            }
            Action::OpenPr => {
                if let Err(e) = app.open_pr() {
                    app.message(&e);
                }
            }
            Action::None => {}
        }
    }
    // On a terminal shutdown (`q` waits for updates), give the updater a brief opportunity to finish
    // and keep draining the watch pipe while it releases its review lock.
    // A longer update may complete independently of this dashboard.
    // A closed terminal cannot be restored, so report that only afterwards.
    let left = screen.leave().map_err(err);
    if app.updater.is_some() {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.updater.is_some() && Instant::now() < deadline {
            app.poll_update();
            app.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    drop(app);
    left.map(|()| ExitCode::SUCCESS)
}
