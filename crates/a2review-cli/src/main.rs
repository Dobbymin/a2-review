mod menu;
mod repos;
mod stream;
mod tui;

use a2review_core::config::{Config, default_config_path, init_config};
use a2review_core::daemon::{daemon_status, install_daemon, uninstall_daemon};
use a2review_core::engine::{poll_once_with_log, verify_pr};
use a2review_core::github::GhClient;
use a2review_core::store::StateStore;
use chrono::Local;
use clap::{Parser, Subcommand};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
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

    /// Use the original line-oriented menu instead of the fullscreen dashboard.
    #[arg(long, global = true)]
    plain: bool,

    /// Output status as JSON when no command is specified.
    #[arg(long)]
    json: bool,

    /// Run without a subcommand to open the interactive dashboard
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Internal, noninteractive status or menu preparation.
    #[command(hide = true)]
    TuiProbe { action: tui::Probe },
    /// Internal foreground dialog; conversational prompts never enter the stream.
    #[command(hide = true)]
    TuiDialog { action: tui::Dialog },
    /// Manage authentication via the GitHub CLI (no token is stored by A2Review)
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Manage connected GitHub repositories without rewriting unrelated settings
    Repo {
        #[command(subcommand)]
        action: repos::RepoAction,
    },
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
enum AuthAction {
    /// Show the active github.com account
    Status,
    /// Open the browser login flow with gh
    Login,
    /// Log out of github.com through gh (also affects other gh clients)
    Logout,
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
    cfg_path: &Path,
    once: bool,
    interval_override: Option<u64>,
    repo: Option<&str>,
    dry_run: bool,
    as_json: bool,
) -> std::result::Result<ExitCode, String> {
    let load = || Config::load(cfg_path).map_err(|e| e.to_string());
    let mut cfg = load()?;
    if once {
        let mut logger = |msg: &str| {
            if !as_json {
                log_line(msg);
            }
        };
        let reports = poll_once_with_log(&cfg, repo, None, dry_run, &mut logger)
            .map_err(|e| e.to_string())?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&reports).unwrap_or_else(|_| "[]".into())
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    let poll_interval = |cfg: &Config| interval_override.unwrap_or(cfg.poll_interval_secs).max(5);
    log_line(&format!(
        "Foreground watch started (interval={}s, dry_run={}) — Ctrl+C to stop",
        poll_interval(&cfg),
        dry_run
    ));
    loop {
        let poll_secs = poll_interval(&cfg);
        let mut logger = |msg: &str| {
            if !as_json {
                log_line(msg);
            }
        };
        match poll_once_with_log(&cfg, repo, None, dry_run, &mut logger) {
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
        // Never reuse stale repository permissions for the next tick. An
        // invalid, unreadable or deleted config stops the watch without polling.
        cfg = load()?;
    }
}

fn run() -> std::result::Result<ExitCode, String> {
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(default_config_path);

    let command = match (cli.command, cli.json) {
        (None, true) => Commands::Status { json: true },
        (None, false) if !cli.plain && tui::interactive() => return tui::run(&cfg_path),
        (None, false) => return menu::run_interactive(&cfg_path),
        (
            Some(Commands::Review {
                pr, repo, dry_run, ..
            }),
            true,
        ) => Commands::Review {
            pr,
            repo,
            dry_run,
            json: true,
        },
        (
            Some(Commands::Watch {
                once,
                interval,
                repo,
                dry_run,
                ..
            }),
            true,
        ) => Commands::Watch {
            once,
            interval,
            repo,
            dry_run,
            json: true,
        },
        (Some(Commands::Status { .. }), true) => Commands::Status { json: true },
        (Some(_), true) => return Err("--json is supported for status, review, and watch".into()),
        (Some(command), false) => command,
    };

    match command {
        Commands::TuiProbe { action } => {
            println!("{}", action.execute(&cfg_path)?);
            Ok(ExitCode::SUCCESS)
        }
        Commands::TuiDialog { action } => tui::dialog(&cfg_path, action).map(|_| ExitCode::SUCCESS),
        Commands::Auth { action } => menu::auth_command(&cfg_path, action),
        Commands::Repo { action } => repos::run(&cfg_path, action).map(|()| ExitCode::SUCCESS),
        Commands::Init {
            repo,
            local_path,
            force,
        } => {
            init_config(&cfg_path, repo.as_deref(), local_path.as_deref(), force)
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
        } => run_watch_loop(&cfg_path, once, interval, repo.as_deref(), dry_run, json),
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
