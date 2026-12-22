mod menu;
mod repos;
mod stream;
mod tui;
#[cfg(unix)]
mod update;
mod update_runtime;

use a2review_core::adapters::stop_reviewer_with_process;
use a2review_core::config::{Config, default_config_path, init_config};
use a2review_core::daemon::{daemon_status, install_daemon, uninstall_daemon};
use a2review_core::doctor::{CheckSeverity, run_doctor};
use a2review_core::engine::{ReviewOptions, poll_once_with_options, verify_with_config};
use a2review_core::events::{EventEntry, EventFilter, EventKind, append_event, read_events};
use a2review_core::github::GhClient;
use a2review_core::model::{GateStatus, ReviewActionReport, ReviewStatus};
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
        force: bool,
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
        verbose: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect structured review/skip/error events from events.jsonl
    Logs {
        #[arg(long)]
        errors_only: bool,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        pr: Option<u64>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Diagnose config, GitHub CLI, reviewer binaries, state dir, lock, and daemon
    Doctor {
        #[arg(long)]
        smoke: bool,
        #[arg(long)]
        json: bool,
    },
    /// Install the latest stable official release without interrupting a review
    Update,
    /// Internal, read-only update compatibility check.
    #[command(hide = true)]
    UpdateProbe,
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

fn review_summary(
    status: ReviewStatus,
    gate: GateStatus,
    round: usize,
    findings: usize,
    cross_family: bool,
) -> String {
    let cross = if status == ReviewStatus::SameFamilyBlocked {
        "SAME-FAMILY BLOCKED"
    } else if cross_family {
        "CROSS-FAMILY"
    } else {
        "NOT CONFIRMED"
    };
    let status = match status {
        ReviewStatus::SameFamilyBlocked => "SAME-FAMILY BLOCKED".into(),
        ReviewStatus::DeterministicFailed => "DETERMINISTIC FAILED".into(),
        ReviewStatus::NeedsHuman => "NEEDS HUMAN".into(),
        other => format!("{other:?}"),
    };
    let round = if round == 0 {
        "-".into()
    } else {
        round.to_string()
    };
    format!("[{status}] gate={gate} cross={cross} round={round} findings={findings}")
}

fn log_review_reports(reports: &[ReviewActionReport], verbose: bool) {
    for report in reports {
        if !verbose && report.status == ReviewStatus::Skipped {
            continue;
        }
        let warning = matches!(
            report.status,
            ReviewStatus::SameFamilyBlocked
                | ReviewStatus::DeterministicFailed
                | ReviewStatus::NeedsHuman
        );
        let warning = if warning { "WARNING " } else { "" };
        let sha: String = report.head_sha.chars().take(7).collect();
        log_line(&format!(
            "{warning}{}#{}@{} {}",
            report.repo,
            report.pr_number,
            sha,
            review_summary(
                report.status,
                report.deterministic_gate_status,
                report.round_number,
                report.findings_count,
                report.cross_family,
            )
        ));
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

fn run_watch_loop(
    cfg_path: &Path,
    once: bool,
    interval_override: Option<u64>,
    repo: Option<&str>,
    dry_run: bool,
    verbose: bool,
    as_json: bool,
) -> std::result::Result<ExitCode, String> {
    let load = || Config::load(cfg_path).map_err(|e| e.to_string());
    let mut cfg = load()?;
    let binary = update_runtime::RunningBinary::capture();
    stop_reviewer_with_process();
    let opts = ReviewOptions {
        dry_run,
        force: false,
        verbose,
    };
    if once {
        let Some(_review) = binary.admit_review()? else {
            return Ok(ExitCode::SUCCESS);
        };
        let mut logger = |msg: &str| {
            if !as_json {
                log_line(msg);
            }
        };
        let reports = poll_once_with_options(&cfg, repo, None, opts, &mut logger).map_err(|e| {
            let _ = append_event(
                &cfg.state_dir,
                &EventEntry::new(EventKind::PollError, e.to_string()),
            );
            e.to_string()
        })?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&reports).unwrap_or_else(|_| "[]".into())
            );
        } else {
            log_review_reports(&reports, verbose);
        }
        return Ok(ExitCode::SUCCESS);
    }

    let poll_interval = |cfg: &Config| interval_override.unwrap_or(cfg.poll_interval_secs).max(5);
    let startup = format!(
        "Foreground watch started (interval={}s, dry_run={}) — Ctrl+C to stop",
        poll_interval(&cfg),
        dry_run
    );
    if as_json {
        eprintln!("{startup}");
    } else {
        log_line(&startup);
    }
    loop {
        if binary.ready_replacement() {
            return binary.relaunch();
        }
        let Some(review) = binary.admit_review()? else {
            thread::sleep(Duration::from_millis(250));
            continue;
        };
        let poll_secs = poll_interval(&cfg);
        let mut logger = |msg: &str| {
            if !as_json {
                log_line(msg);
            }
        };
        match poll_once_with_options(&cfg, repo, None, opts, &mut logger) {
            Ok(reports) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&reports).unwrap_or_else(|_| "[]".into())
                    );
                } else {
                    log_review_reports(&reports, verbose);
                    if verbose {
                        log_line(&format!("next check in {}s...", poll_secs));
                    }
                }
            }
            Err(e) => {
                let _ = append_event(
                    &cfg.state_dir,
                    &EventEntry::new(EventKind::PollError, e.to_string()),
                );
                if as_json {
                    eprintln!("poll error: {e}");
                } else {
                    log_line(&format!("poll error: {e}"));
                }
            }
        }
        drop(review);
        let sleep_started = std::time::Instant::now();
        let interval = Duration::from_secs(poll_secs);
        while !binary.ready_replacement() {
            let remaining = interval.saturating_sub(sleep_started.elapsed());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(250)));
        }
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
                pr,
                repo,
                dry_run,
                force,
                ..
            }),
            true,
        ) => Commands::Review {
            pr,
            repo,
            dry_run,
            force,
            json: true,
        },
        (
            Some(Commands::Watch {
                once,
                interval,
                repo,
                dry_run,
                verbose,
                ..
            }),
            true,
        ) => Commands::Watch {
            once,
            interval,
            repo,
            dry_run,
            verbose,
            json: true,
        },
        (
            Some(Commands::Logs {
                errors_only,
                repo,
                pr,
                limit,
                ..
            }),
            true,
        ) => Commands::Logs {
            errors_only,
            repo,
            pr,
            limit,
            json: true,
        },
        (Some(Commands::Doctor { smoke, .. }), true) => Commands::Doctor { smoke, json: true },
        (Some(Commands::Status { .. }), true) => Commands::Status { json: true },
        (Some(_), true) => {
            return Err("--json is supported for status, review, watch, logs, and doctor".into());
        }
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
        Commands::Update => update_runtime::run_update(&cfg_path).map(|()| ExitCode::SUCCESS),
        Commands::UpdateProbe => update_runtime::probe(&cfg_path).map(|()| ExitCode::SUCCESS),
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
            force,
            json,
        } => {
            let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
            let binary = update_runtime::RunningBinary::capture();
            let Some(_review) = binary.admit_review()? else {
                return Err(
                    "An update is in progress. Run the review again after it finishes.".into(),
                );
            };
            let target_repo = resolve_repo(&cfg, repo.as_deref())?;
            stop_reviewer_with_process();
            let mut logger = |msg: &str| {
                if !json {
                    log_line(msg);
                }
            };
            let reports = poll_once_with_options(
                &cfg,
                Some(&target_repo),
                Some(pr),
                ReviewOptions {
                    dry_run,
                    force,
                    verbose: true,
                },
                &mut logger,
            )
            .map_err(|e| e.to_string())?;
            // The dashboard must not take a skipped run for a finished review.
            if reports.is_empty() && std::env::var_os("A2REVIEW_TUI_REVIEW").is_some() {
                return Err(
                    "리뷰를 시작하지 못했습니다. 다른 리뷰가 실행 중이거나 저장소가 꺼져 있습니다."
                        .into(),
                );
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&reports).unwrap_or_else(|_| "[]".into())
                );
            } else {
                log_review_reports(&reports, true);
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Watch {
            once,
            interval,
            repo,
            dry_run,
            verbose,
            json,
        } => run_watch_loop(
            &cfg_path,
            once,
            interval,
            repo.as_deref(),
            dry_run,
            verbose,
            json,
        ),
        Commands::Logs {
            errors_only,
            repo,
            pr,
            limit,
            json,
        } => {
            let cfg = Config::load(&cfg_path).map_err(|e| e.to_string())?;
            let entries = read_events(
                &cfg.state_dir,
                &EventFilter {
                    errors_only,
                    repo,
                    pr_number: pr,
                    limit,
                },
            )
            .map_err(|e| e.to_string())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into())
                );
            } else if entries.is_empty() {
                println!("No matching events.");
            } else {
                for e in entries {
                    let ts = e.timestamp.with_timezone(&Local).format("%m-%d %H:%M:%S");
                    let target = match (e.repo.as_deref(), e.pr_number, e.head_sha.as_deref()) {
                        (Some(r), Some(n), Some(sha)) => {
                            format!(" {r}#{n}@{}", sha.chars().take(7).collect::<String>())
                        }
                        (Some(r), Some(n), None) => format!(" {r}#{n}"),
                        (Some(r), None, _) => format!(" {r}"),
                        _ => String::new(),
                    };
                    let reason = e
                        .reason_code
                        .as_deref()
                        .map(|c| format!(" [{c}]"))
                        .unwrap_or_default();
                    let rev = e
                        .reviewer_id
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    println!("[{ts}] {:?}{reason}{target}{rev} — {}", e.kind, e.message);
                    if let Some(diag) = e.diagnostic {
                        println!("    diag: {diag}");
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor { smoke, json } => {
            let report = run_doctor(&cfg_path, smoke);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else {
                for c in &report.checks {
                    let tag = match c.status {
                        CheckSeverity::Ok => "OK",
                        CheckSeverity::Warn => "WARN",
                        CheckSeverity::Fail => "FAIL",
                    };
                    println!("[{tag:4}] {}: {}", c.name, c.detail);
                }
            }
            Ok(if report.has_failure() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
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
            let (passed, msg) = verify_with_config(&gh, &target_repo, pr, require_docs, Some(&cfg))
                .map_err(|e| e.to_string())?;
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
                    let sha: String = rec.head_sha.chars().take(7).collect();
                    println!(
                        "  {}#{}@{} {} reviewer={} ({})",
                        rec.repo,
                        rec.pr_number,
                        sha,
                        review_summary(
                            rec.status,
                            rec.deterministic_gate_status,
                            rec.round_number,
                            rec.findings_count,
                            rec.cross_family
                        ),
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
            let _ = writeln!(io::stderr().lock(), "error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_distinguish_blocked_human_and_unrun_gate() {
        let blocked = review_summary(
            ReviewStatus::SameFamilyBlocked,
            GateStatus::Skipped,
            1,
            0,
            false,
        );
        assert!(blocked.contains("[SAME-FAMILY BLOCKED]"));
        assert!(blocked.contains("cross=SAME-FAMILY BLOCKED"));
        let failed = review_summary(
            ReviewStatus::DeterministicFailed,
            GateStatus::Fail,
            1,
            0,
            true,
        );
        assert!(failed.contains("[DETERMINISTIC FAILED] gate=FAIL cross=CROSS-FAMILY"));
        let human = review_summary(ReviewStatus::NeedsHuman, GateStatus::Skipped, 4, 0, false);
        assert!(human.contains("[NEEDS HUMAN] gate=SKIPPED cross=NOT CONFIRMED round=4"));
        assert!(!human.contains("PASS"));
    }
}
