//! Account handling and the status summary printed instead of the dashboard.
use crate::{AuthAction, tui};
use a2review_core::config::Config;
use a2review_core::daemon::daemon_status;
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
        return Err("먼저 GitHub에 로그인하세요.".into());
    }
    cfg.filter(|c| c.repos.iter().any(|r| r.enabled))
        .ok_or_else(|| "활성 저장소가 없습니다. 저장소를 추가하거나 켜세요.".into())
}

const COMMANDS: [(&str, &str); 9] = [
    ("a2review", "대시보드 (대화형 터미널)"),
    ("a2review auth login", "GitHub 로그인"),
    ("a2review repo add owner/repo", "저장소 연결"),
    (
        "a2review review 42 --repo owner/repo --dry-run",
        "PR 하나 미리보기",
    ),
    ("a2review review 42 --repo owner/repo", "PR 하나 리뷰"),
    ("a2review daemon install", "자동 리뷰 켜기"),
    ("a2review daemon uninstall", "자동 리뷰 끄기"),
    ("a2review update", "업데이트"),
    ("a2review --help", "전체 명령"),
];

/// Status and commands only: no prompt, no write and no review, so it is safe
/// in scripts and with a closed stdin.
pub(crate) fn print_summary(path: &Path) -> Result<ExitCode, String> {
    let cfg = Config::load_optional(path).map_err(|e| e.to_string())?;
    let failed = |e: String| format!("확인 실패: {e}");
    let account = gh_for(cfg.as_ref())
        .auth_status()
        .map_or_else(|e| failed(e.to_string()), |s| describe_auth(&s));
    let daemon = daemon_status().map_or_else(|e| failed(e.to_string()), |s| tui::short_daemon(&s));
    let list = |items: Vec<String>| {
        if items.is_empty() {
            "없음".to_owned()
        } else {
            items.join(", ")
        }
    };
    let off = |enabled: bool| if enabled { "" } else { " (꺼짐)" };
    let repos = cfg.iter().flat_map(|c| &c.repos);
    let repos = list(
        repos
            .map(|r| format!("{}{}", r.repo, off(r.enabled)))
            .collect(),
    );
    let reviewers = cfg.iter().flat_map(|c| &c.reviewers);
    let reviewers = list(
        reviewers
            .filter(|r| r.enabled)
            .map(|r| format!("{} ({})", r.id, r.model))
            .collect(),
    );
    println!("A2Review {}\n", env!("CARGO_PKG_VERSION"));
    println!("GitHub: {account}");
    println!("저장소: {repos}");
    println!("리뷰어: {reviewers}");
    println!("자동 리뷰: {daemon}\n");
    println!("명령");
    for (command, what) in COMMANDS {
        println!("  {command:<48}{what}");
    }
    Ok(ExitCode::SUCCESS)
}
