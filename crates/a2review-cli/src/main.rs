use a2review_core::config::{Config, default_config_path, default_config_toml, home_dir};
use a2review_core::daemon::{daemon_status, install_daemon, uninstall_daemon};
use a2review_core::engine::{poll_once_with_log, verify_pr};
use a2review_core::github::GhClient;
use a2review_core::store::StateStore;
use chrono::Local;
use clap::{Parser, Subcommand};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "a2review",
    version,
    about = "A2Review (Auto to Review & AI to Review) — Automated cross-model AI Agent PR code reviewer"
)]
struct Cli {
    /// Path to config.toml (default: ~/.config/a2review/config.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Run without a subcommand to open the interactive mode selector
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Create a starter config.toml
    Init {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        local_path: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Review a single PR immediately
    Review {
        pr: u64,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Watch configured repos in foreground (runs while terminal is open) or --once
    Watch {
        #[arg(long)]
        once: bool,
        #[arg(long)]
        interval: Option<u64>,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Manage background OS daemon (macOS launchd / Linux systemd --user)
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Verify that a PR's latest HEAD SHA has a valid cross-model PASS review
    Verify {
        pr: u64,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        require_docs: bool,
    },
    /// Show recent review records and daemon status
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    Install {
        #[arg(long)]
        interval: Option<u64>,
    },
    Uninstall,
    Status,
}

fn log_line(msg: &str) {
    let ts = Local::now().format("%H:%M:%S");
    println!("[{ts}] {msg}");
    let _ = io::stdout().flush();
}

fn resolve_repo(cfg: &Config, repo_arg: Option<&str>) -> std::result::Result<String, String> {
    if let Some(r) = repo_arg {
        return Ok(r.to_string());
    }
    let enabled: Vec<_> = cfg.repos.iter().filter(|r| r.enabled).collect();
    if enabled.len() == 1 {
        return Ok(enabled[0].repo.clone());
    }
    Err("multiple or zero repos configured; pass --repo <owner/name>".into())
}

fn run_watch_loop(
    cfg: &Config,
    once: bool,
    poll_secs: u64,
    repo: Option<&str>,
    dry_run: bool,
    as_json: bool,
) -> std::result::Result<ExitCode, String> {
    if once {
        let mut logger = |msg: &str| {
            if !as_json {
                log_line(msg);
            }
        };
        let reports =
            poll_once_with_log(cfg, repo, None, dry_run, &mut logger).map_err(|e| e.to_string())?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&reports).unwrap_or_else(|_| "[]".into())
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    log_line(&format!(
        "Foreground watch started (interval={}s, dry_run={}) — Ctrl+C to stop",
        poll_secs, dry_run
    ));
    loop {
        let mut logger = |msg: &str| {
            if !as_json {
                log_line(msg);
            }
        };
        match poll_once_with_log(cfg, repo, None, dry_run, &mut logger) {
            Ok(reports) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&reports).unwrap_or_else(|_| "[]".into())
                    );
                } else {
                    log_line(&format!("next check in {}s...", poll_secs));
                }
            }
            Err(e) => log_line(&format!("poll error: {e}")),
        }
        thread::sleep(Duration::from_secs(poll_secs));
    }
}

fn run_interactive(cfg_path: &Path) -> std::result::Result<ExitCode, String> {
    if !cfg_path.exists() {
        println!(
            "A2Review — 설정 파일이 아직 없습니다: {}",
            cfg_path.display()
        );
        println!("먼저 `a2review init --repo owner/repo`를 실행하세요.");
        return Ok(ExitCode::FAILURE);
    }

    let cfg = Config::load(cfg_path).map_err(|e| e.to_string())?;
    let enabled_repos: Vec<&str> = cfg
        .repos
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.repo.as_str())
        .collect();
    let enabled_reviewers: Vec<String> = cfg
        .reviewers
        .iter()
        .filter(|r| r.enabled)
        .map(|r| format!("{}({})", r.id, r.family))
        .collect();
    let d_status = daemon_status()
        .unwrap_or_else(|_| "unknown".into())
        .lines()
        .next()
        .unwrap_or("unknown")
        .to_string();

    println!("=== A2Review (Auto to Review & AI to Review) ===");
    println!("Repos    : {}", enabled_repos.join(", "));
    println!("Reviewers: {}", enabled_reviewers.join(", "));
    println!("Daemon   : {d_status}");
    println!();
    println!("실행 모드를 선택하세요:");
    println!("  1) Foreground Watch  — 터미널 실행 중 실시간 감시 + 진행 로그");
    println!("  2) Background Daemon — OS 데몬 등록/실행 + 로그 스트림 보기");
    println!("  3) One-shot Review   — 열린 PR 1회 점검·리뷰");
    println!("  4) Dry-run Check     — 실행 없이 매칭 결과만 미리보기");
    println!("  5) Daemon Stop       — 백그라운드 데몬 중지·해제");
    println!("  q) 종료");
    print!("선택 [1]: ");
    let _ = io::stdout().flush();

    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|e| e.to_string())?;
    let choice = input.trim();

    match choice {
        "" | "1" => run_watch_loop(
            &cfg,
            false,
            cfg.poll_interval_secs.max(5),
            None,
            false,
            false,
        ),
        "2" => {
            let bin = std::env::current_exe().map_err(|e| e.to_string())?;
            let msg = install_daemon(&bin, cfg_path, cfg.poll_interval_secs.max(15))
                .map_err(|e| e.to_string())?;
            log_line(&msg);
            if cfg!(target_os = "macos") {
                let log_path = home_dir().join("Library").join("Logs").join("a2review.log");
                log_line(&format!(
                    "Streaming {} (Ctrl+C to detach; daemon keeps running)...",
                    log_path.display()
                ));
                let _ = Command::new("tail")
                    .args(["-n", "20", "-f"])
                    .arg(&log_path)
                    .status();
            }
            Ok(ExitCode::SUCCESS)
        }
        "3" => run_watch_loop(
            &cfg,
            true,
            cfg.poll_interval_secs.max(5),
            None,
            false,
            false,
        ),
        "4" => run_watch_loop(&cfg, true, cfg.poll_interval_secs.max(5), None, true, false),
        "5" => {
            let msg = uninstall_daemon().map_err(|e| e.to_string())?;
            log_line(&msg);
            Ok(ExitCode::SUCCESS)
        }
        "q" | "Q" => Ok(ExitCode::SUCCESS),
        other => Err(format!("알 수 없는 선택: {other}")),
    }
}

fn run() -> std::result::Result<ExitCode, String> {
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(default_config_path);

    let Some(command) = cli.command else {
        return run_interactive(&cfg_path);
    };

    match command {
        Commands::Init {
            repo,
            local_path,
            force,
        } => {
            if cfg_path.exists() && !force {
                return Err(format!(
                    "{} already exists (pass --force to overwrite)",
                    cfg_path.display()
                ));
            }
            if let Some(parent) = cfg_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::write(
                &cfg_path,
                default_config_toml(repo.as_deref(), local_path.as_deref()),
            )
            .map_err(|e| e.to_string())?;
            println!("Created {}", cfg_path.display());
            Ok(ExitCode::SUCCESS)
        }
        Commands::Review {
            pr,
            repo,
            dry_run,
            json,
        } => {
            let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
            let target_repo = resolve_repo(&cfg, repo.as_deref())?;
            let mut logger = |msg: &str| {
                if !json {
                    log_line(msg);
                }
            };
            let reports =
                poll_once_with_log(&cfg, Some(&target_repo), Some(pr), dry_run, &mut logger)
                    .map_err(|e| e.to_string())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&reports).unwrap_or_else(|_| "[]".into())
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Watch {
            once,
            interval,
            repo,
            dry_run,
            json,
        } => {
            let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
            let poll_secs = interval.unwrap_or(cfg.poll_interval_secs).max(5);
            run_watch_loop(&cfg, once, poll_secs, repo.as_deref(), dry_run, json)
        }
        Commands::Daemon { action } => match action {
            DaemonAction::Install { interval } => {
                let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
                let bin = std::env::current_exe().map_err(|e| e.to_string())?;
                let secs = interval.unwrap_or(cfg.poll_interval_secs).max(15);
                let msg = install_daemon(&bin, &cfg_path, secs).map_err(|e| e.to_string())?;
                println!("{msg}");
                Ok(ExitCode::SUCCESS)
            }
            DaemonAction::Uninstall => {
                let msg = uninstall_daemon().map_err(|e| e.to_string())?;
                println!("{msg}");
                Ok(ExitCode::SUCCESS)
            }
            DaemonAction::Status => {
                let msg = daemon_status().map_err(|e| e.to_string())?;
                println!("{msg}");
                Ok(ExitCode::SUCCESS)
            }
        },
        Commands::Verify {
            pr,
            repo,
            require_docs,
        } => {
            let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
            let target_repo = resolve_repo(&cfg, repo.as_deref())?;
            let gh = GhClient::new(&cfg.gh_bin);
            let (passed, msg) =
                verify_pr(&gh, &target_repo, pr, require_docs).map_err(|e| e.to_string())?;
            println!("{msg}");
            Ok(if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Commands::Status { json } => {
            let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
            let store = StateStore::load(&cfg.state_dir).map_err(|e| e.to_string())?;
            let daemon = daemon_status().unwrap_or_else(|e| format!("error: {e}"));
            if json {
                let out = serde_json::json!({
                    "schema_version": store.data.schema_version,
                    "daemon": daemon,
                    "records": store.data.records,
                    "daily_counts": store.data.daily_counts,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("Daemon: {daemon}");
                println!("Tracked reviews: {}", store.data.records.len());
                for rec in store.data.records.values().rev().take(10) {
                    println!(
                        "  {}#{}@{} [{:?}] reviewer={} ({})",
                        rec.repo,
                        rec.pr_number,
                        &rec.head_sha[..7.min(rec.head_sha.len())],
                        rec.status,
                        rec.reviewer_id,
                        rec.updated_at.format("%Y-%m-%d %H:%M")
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
