//! Full-screen UI; the old line menu and all explicit subcommands stay independent.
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
    stream::{Capture, CaptureKind, ShutdownSignals, shutdown_requested},
};
use a2review_core::{
    config::{Config, set_repo_enabled},
    daemon::{daemon_is_active, daemon_status, install_daemon, uninstall_daemon},
    engine::read_heartbeat,
    events::{EventFilter, read_events},
    github::{AuthStatus, GhClient},
    store::StateStore,
};
use chrono::{Local, Utc};
use crossterm::{
    cursor::{Hide, Show},
    event::{self, DisableMouseCapture, EnableMouseCapture, Event},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use state::{Action, MENU, State, View};
use std::{
    io::{self, IsTerminal, Stdout},
    panic,
    path::Path,
    process::{Command, ExitCode},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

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
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("대화 작업이 완료되지 않았습니다 ({status}).")),
            Err(e) => Err(e.to_string()),
        }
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
    capture_kind: Option<CaptureKind>,
    deferred_capture: Option<CaptureKind>,
    pending: Option<Pending>,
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
            capture_kind: None,
            deferred_capture: None,
            pending: None,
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
    fn start_capture(
        &mut self,
        kind: CaptureKind,
        binary: &crate::update_runtime::RunningBinary,
    ) -> Result<(), String> {
        if binary.replaced() {
            self.deferred_capture = Some(kind);
            return Ok(());
        }
        self.capture = Some(Capture::start(
            self.path,
            kind,
            binary.generation().as_deref(),
        )?);
        self.capture_kind = Some(kind);
        Ok(())
    }
    fn repos(&mut self, cfg: Option<&Config>) {
        self.state.repos = cfg
            .into_iter()
            .flat_map(|c| &c.repos)
            .map(|r| (r.repo.clone(), r.enabled))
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
        match StateStore::load(&cfg.state_dir) {
            Ok(store) => {
                self.store_error.clear();
                let cards = self.board.cards(&cfg, &store.data, Utc::now());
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
        self.capture.is_some()
            || self.updater.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|p| !matches!(p.after, After::Inspect(_)))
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

    fn poll_probe(&mut self, binary: &crate::update_runtime::RunningBinary) -> bool {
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
                After::Start(kind) => {
                    let daemon = matches!(kind, CaptureKind::Logs);
                    if let Some(message) = value.as_str() {
                        self.message(message);
                    }
                    self.start_capture(kind, binary)?;
                    if daemon && self.deferred_capture.is_none() {
                        self.refresh(false)?;
                    }
                }
                After::StopDaemon => {
                    if let Some(message) = value.as_str() {
                        self.message(message);
                    }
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
        for line in stdout.into_iter().chain(stderr) {
            self.state.push_line(&line);
        }
        match result {
            Ok(false) => {}
            done => {
                self.capture = None;
                self.capture_kind = None;
                self.refresh_now();
                let status = match done {
                    Ok(_) => "스트림이 종료되었습니다.".into(),
                    Err(error) => error,
                };
                if self.updater.is_some() || self.rejected_update.is_some() {
                    // Do not obscure the update outcome when the old watch
                    // notices replacement and closes its own stream.
                    self.state.push_line(&status);
                } else {
                    self.message(&status);
                }
            }
        }
        changed
    }
    fn toggle(&mut self) -> Result<(), String> {
        if let Some((slug, enabled)) = self.state.repos.get(self.state.menu_index - MENU.len()) {
            set_repo_enabled(self.path, slug, !enabled).map_err(err)?;
            self.reload();
            self.refresh_now();
        }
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
        if (self.capture.is_some() && i != state::MENU_UPDATE)
            || self
                .pending
                .as_ref()
                .is_some_and(|p| !matches!(p.after, After::Inspect(_)))
        {
            return Err("실행 중입니다. 다른 작업을 시작하려면 x로 먼저 중단하세요.".into());
        }
        // Explicit actions supersede the read-only background summary.
        self.pending = None;
        self.onboard = false;
        if i == state::MENU_UPDATE {
            self.updater = Some(Capture::start_update(self.path)?);
            self.show_output();
            self.message("업데이트를 확인합니다.");
            return Ok(());
        }
        if i == 5 || i == 6 {
            let res = screen.suspend_tui(
                self.path,
                if i == 5 { Dialog::Repos } else { Dialog::Auth },
                self.state.mouse,
            );
            if !shutdown_requested() {
                self.refresh(false)?;
            }
            return res;
        }
        let (probe, after) = match i {
            0 => (Probe::Review, After::Start(CaptureKind::Watch)),
            1 => (Probe::EnsureDaemon, After::Start(CaptureKind::Logs)),
            2 => (Probe::Review, After::Start(CaptureKind::Once)),
            3 => (Probe::Review, After::Start(CaptureKind::DryRun)),
            4 => (Probe::StopDaemon, After::StopDaemon),
            _ => return Ok(()),
        };
        self.pending = Some(Pending::start(self.path, probe, after)?);
        self.show_output();
        self.message(MENU[i]);
        Ok(())
    }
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
    let resume = match std::env::var("A2REVIEW_RESUME_STREAM").as_deref() {
        Ok("watch") => Some(CaptureKind::Watch),
        Ok("logs") => Some(CaptureKind::Logs),
        _ => None,
    };
    if let Some(kind) = resume {
        if let Err(e) = app.start_capture(kind, &binary) {
            app.message(&e);
        } else {
            app.show_output();
        }
    }
    let mut draw = true;
    let mut last_reload = Instant::now();
    let mut resume_after_update = None;
    while !shutdown_requested() {
        draw |= app.poll_probe(&binary);
        draw |= app.poll_update();
        if let Some(replacement) = binary.replacement_generation() {
            resume_after_update = app
                .deferred_capture
                .or(app.capture_kind)
                .or(resume_after_update);
            if app.rejected_update.as_deref() != Some(&replacement)
                && binary.ready_replacement()
                && app.pending.is_none()
                && app.updater.is_none()
                && matches!(app.capture_kind, None | Some(CaptureKind::Logs))
            {
                let mode = match resume_after_update {
                    Some(CaptureKind::Watch) => Some("watch"),
                    Some(CaptureKind::Logs) => Some("logs"),
                    _ => None,
                };
                drop(app);
                screen.leave().map_err(err)?;
                return binary.relaunch(mode);
            }
        } else {
            resume_after_update = None;
            if let Some(kind) = app.deferred_capture.take()
                && let Err(e) = app.start_capture(kind, &binary)
            {
                app.message(&e);
            }
        }
        // Managed watch exits at its safe boundary. Keep polling events and
        // rendering while it drains; never wait synchronously inside the UI.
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
        match event::poll(Duration::from_millis(40)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
        let input = match event::read() {
            Ok(input) => input,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        let action = match input {
            Event::Key(key) => app.state.key(key),
            Event::Mouse(mouse) => app.state.click(mouse),
            Event::Resize(_, _) => Action::None,
            _ => continue,
        };
        draw = true;
        match action {
            Action::Quit | Action::Stop if app.updater.is_some() => {
                app.message("업데이트가 끝날 때까지 기다려 주세요.");
            }
            Action::Quit => break,
            Action::Stop => {
                app.capture_kind = None;
                app.deferred_capture = None;
                resume_after_update = None;
                if app.busy() {
                    app.capture = None;
                    app.pending = None;
                    app.message("스트림을 중단했습니다.");
                    app.refresh_now();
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
            }
            Action::OpenPr => {
                if let Err(e) = app.open_pr() {
                    app.message(&e);
                }
            }
            Action::None => {}
        }
    }
    // On a terminal shutdown, give the updater a brief opportunity to finish
    // and keep draining the watch pipe while it releases its review lock.
    // A longer update may complete independently of this dashboard.
    screen.leave().map_err(err)?;
    if shutdown_requested() && app.updater.is_some() {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.updater.is_some() && Instant::now() < deadline {
            app.poll_update();
            app.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    drop(app);
    Ok(ExitCode::SUCCESS)
}
