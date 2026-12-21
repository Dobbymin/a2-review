use a2review_core::config::{Config, default_config_path, default_config_toml};
use a2review_core::daemon::{daemon_status, install_daemon, uninstall_daemon};
use a2review_core::engine::{poll_once, verify_pr};
use a2review_core::github::GhClient;
use a2review_core::model::ReviewActionReport;
use a2review_core::store::StateStore;
use clap::{Parser, Subcommand};
use std::fs;
use std::path::PathBuf;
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

    #[command(subcommand)]
    command: Commands,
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

fn print_reports(reports: &[ReviewActionReport], as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(reports).unwrap_or_else(|_| "[]".into())
        );
        return;
    }
    if reports.is_empty() {
        println!("No matching open PRs (or another instance holds the lock).");
        return;
    }
    for r in reports {
        let sha_short = &r.head_sha[..7.min(r.head_sha.len())];
        println!(
            "[{:?}] {}#{}@{} — {}",
            r.status, r.repo, r.pr_number, sha_short, r.message
        );
    }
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

fn run() -> std::result::Result<ExitCode, String> {
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(default_config_path);

    match cli.command {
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
            let reports = poll_once(&cfg, Some(&target_repo), Some(pr), dry_run)
                .map_err(|e| e.to_string())?;
            print_reports(&reports, json);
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
            if once {
                let reports =
                    poll_once(&cfg, repo.as_deref(), None, dry_run).map_err(|e| e.to_string())?;
                print_reports(&reports, json);
                return Ok(ExitCode::SUCCESS);
            }
            eprintln!(
                "A2Review watching foreground (interval={}s, dry_run={}). Press Ctrl+C to stop.",
                poll_secs, dry_run
            );
            loop {
                match poll_once(&cfg, repo.as_deref(), None, dry_run) {
                    Ok(reports) => print_reports(&reports, json),
                    Err(e) => eprintln!("poll error: {e}"),
                }
                thread::sleep(Duration::from_secs(poll_secs));
            }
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
