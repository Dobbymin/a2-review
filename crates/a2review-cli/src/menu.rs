//! The dashboard re-reads configuration, credentials and service state after every action.
use crate::{AuthAction, log_line, repos, stream::Streams};
use a2review_core::config::Config;
use a2review_core::daemon::{daemon_is_active, daemon_status, install_daemon, uninstall_daemon};
use a2review_core::github::{AuthStatus, GhClient};
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

const GH_MISSING: &str = "gh CLI를 설치하고 다시 시도하세요: https://cli.github.com/";

pub(crate) fn gh_for(cfg: Option<&Config>) -> GhClient {
    GhClient::new(cfg.map_or("gh", |c| c.gh_bin.as_str()))
}

pub(crate) fn describe_auth(status: &AuthStatus) -> String {
    match status {
        AuthStatus::LoggedIn(user) => format!("@{user}"),
        AuthStatus::LoggedOut => "미로그인 (a2review auth login)".into(),
        AuthStatus::Missing => format!("미설치. {GH_MISSING}"),
    }
}

pub(crate) fn auth_command(path: &Path, action: AuthAction) -> Result<ExitCode, String> {
    let cfg = Config::load_optional(path).map_err(|e| e.to_string())?;
    let gh = gh_for(cfg.as_ref());
    match action {
        AuthAction::Status => {
            let status = gh.auth_status().map_err(|e| e.to_string())?;
            println!("GitHub: {}", describe_auth(&status));
            Ok(if matches!(status, AuthStatus::LoggedIn(_)) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        AuthAction::Login => gh
            .auth_login()
            .map(|()| ExitCode::SUCCESS)
            .map_err(|e| e.to_string()),
        AuthAction::Logout => gh
            .auth_logout()
            .map(|()| ExitCode::SUCCESS)
            .map_err(|e| e.to_string()),
    }
}

/// None is EOF; a closed stdin is never consent to log in, start a reviewer or write config.
fn prompt(message: &str) -> Result<Option<String>, String> {
    print!("{message}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut buf = String::new();
    match io::stdin().read_line(&mut buf).map_err(|e| e.to_string())? {
        0 => Ok(None),
        _ => Ok(Some(buf.trim().to_owned())),
    }
}

fn report<T>(result: Result<T, String>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!("오류: {error}");
            None
        }
    }
}

pub(crate) fn offer_login(gh: &GhClient) -> Result<bool, String> {
    if prompt("브라우저에서 GitHub에 로그인할까요? [y/N]: ")?
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "y" | "yes"))
    {
        gh.auth_login().map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn auth_menu(gh: &GhClient, status: Option<&AuthStatus>) -> Result<bool, String> {
    match status {
        Some(AuthStatus::LoggedIn(user)) => {
            println!(
                "GitHub: @{user}. 로그아웃하면 같은 자격 증명을 쓰는 다른 도구에도 영향을 줄 수 있습니다."
            );
            if prompt("gh 로그아웃을 진행할까요? [y/N]: ")?
                .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "y" | "yes"))
            {
                gh.auth_logout().map_err(|e| e.to_string())?;
            }
            Ok(false)
        }
        Some(AuthStatus::Missing) => Err(GH_MISSING.into()),
        Some(AuthStatus::LoggedOut) => offer_login(gh),
        None => {
            Err("GitHub 인증 상태를 확인할 수 없습니다. a2review auth status로 확인하세요.".into())
        }
    }
}

pub(crate) fn review_config<'a>(
    cfg: Option<&'a Config>,
    status: Option<&AuthStatus>,
) -> Result<&'a Config, String> {
    if !matches!(status, Some(AuthStatus::LoggedIn(_))) {
        return Err("먼저 GitHub 인증 상태를 확인하세요 (메뉴 7).".into());
    }
    cfg.filter(|c| c.repos.iter().any(|r| r.enabled))
        .ok_or_else(|| "활성 저장소가 없습니다. 저장소 관리(6)에서 추가하거나 활성화하세요.".into())
}

pub(crate) fn run_interactive(path: &Path) -> Result<ExitCode, String> {
    let streams = Streams::new()?;
    let mut first = true;
    let mut offer_picker = true;
    loop {
        let cfg = Config::load_optional(path).map_err(|e| e.to_string())?;
        let gh = gh_for(cfg.as_ref());
        let status = report(gh.auth_status().map_err(|e| e.to_string()));

        // Onboarding never overwrites an existing config or starts a review.
        if first {
            first = false;
            if matches!(status, Some(AuthStatus::LoggedOut)) {
                println!("GitHub: 미로그인");
                if report(offer_login(&gh)) == Some(true) {
                    continue; // Re-read the principal before selecting any repositories.
                }
            }
        }
        if offer_picker && cfg.is_none() && matches!(status, Some(AuthStatus::LoggedIn(_))) {
            offer_picker = false;
            println!("첫 설정: 연결할 저장소를 선택하세요.");
            report(repos::add_interactively(path, &gh));
            continue;
        }

        let daemon = daemon_status().unwrap_or_else(|e| format!("확인 실패: {e}"));
        println!("\n=== A2Review ===");
        println!(
            "GitHub: {}",
            status
                .as_ref()
                .map(describe_auth)
                .unwrap_or_else(|| "확인 실패".into())
        );
        let active: Vec<_> = cfg
            .iter()
            .flat_map(|c| &c.repos)
            .filter(|r| r.enabled)
            .map(|r| r.repo.as_str())
            .collect();
        println!(
            "Repos: {}",
            if active.is_empty() {
                "없음".into()
            } else {
                active.join(", ")
            }
        );
        let reviewers: Vec<_> = cfg
            .iter()
            .flat_map(|c| &c.reviewers)
            .filter(|r| r.enabled)
            .map(|r| format!("{}({})", r.id, r.family))
            .collect();
        println!("Reviewers: {}", reviewers.join(", "));
        println!("Daemon: {}", daemon.lines().next().unwrap_or("unknown"));
        println!("  1) Foreground Watch   활성 저장소의 PR 감시·리뷰");
        println!("  2) Background Daemon  데몬 시작 또는 로그 보기");
        println!("  3) One-shot Review    열린 PR 1회 점검·리뷰");
        println!("  4) Dry-run Check      리뷰·게이트 실행 없이 매칭 미리보기");
        println!("  5) Daemon Stop        백그라운드 데몬 중지·해제");
        println!("  6) 저장소 관리");
        println!("  7) GitHub 인증");
        println!("  8) 업데이트 (Update)");
        println!("  q) 종료");
        let Some(choice) = prompt("선택: ")? else {
            break;
        };
        let result: Result<(), String> = match choice.as_str() {
            "q" | "Q" => break,
            "" => continue,
            "1" => review_config(cfg.as_ref(), status.as_ref()).and_then(|_| streams.watch(path)),
            "2" => (|| {
                if daemon_is_active().map_err(|e| e.to_string())? {
                    log_line("이미 등록된 데몬의 로그를 표시합니다.");
                } else {
                    let c = review_config(cfg.as_ref(), status.as_ref())?;
                    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                    log_line(
                        &install_daemon(&exe, path, c.poll_interval_secs.max(15))
                            .map_err(|e| e.to_string())?,
                    );
                }
                streams.daemon_logs()
            })(),
            "3" | "4" => review_config(cfg.as_ref(), status.as_ref())
                .and_then(|_| streams.watch_once(path, choice == "4")),
            "5" => uninstall_daemon()
                .map(|m| log_line(&m))
                .map_err(|e| e.to_string()),
            "6" if cfg.is_none() => repos::add_interactively(path, &gh),
            "6" => repos::manage(path),
            "7" => auth_menu(&gh, status.as_ref()).map(|logged_in| {
                if logged_in {
                    offer_picker = true;
                }
            }),
            "8" => {
                let binary = crate::update_runtime::RunningBinary::capture();
                match crate::update_runtime::run_update(path) {
                    Ok(()) if binary.replaced() => return binary.relaunch(None),
                    result => result,
                }
            }
            _ => Err(format!("알 수 없는 선택: {choice}")),
        };
        report(result);
    }
    Ok(ExitCode::SUCCESS)
}
