use crate::adapters::run_reviewer;
use crate::config::{Config, ReviewerProfile};
use crate::daemon::daemon_status;
use crate::github::{AuthStatus, GhClient};
use crate::store::ProcessLock;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSeverity {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckSeverity,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn has_failure(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckSeverity::Fail)
    }
}

fn check_reviewer(profile: &ReviewerProfile, smoke: bool) -> DoctorCheck {
    let bin = profile
        .bin
        .clone()
        .unwrap_or_else(|| format!("{:?}", profile.adapter).to_lowercase());
    let version_out = Command::new(&bin).arg("--version").output();
    let version_detail = match version_out {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("ok")
                .trim()
                .to_string();
            let err_line = if line.is_empty() {
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .next()
                    .unwrap_or("ok")
                    .trim()
                    .to_string()
            } else {
                line
            };
            format!("bin={bin} ({err_line})")
        }
        Ok(out) => {
            return DoctorCheck {
                name: format!("reviewer:{}", profile.id),
                status: CheckSeverity::Fail,
                detail: format!("{bin} --version exited with {}", out.status),
            };
        }
        Err(e) => {
            return DoctorCheck {
                name: format!("reviewer:{}", profile.id),
                status: CheckSeverity::Fail,
                detail: format!("cannot execute {bin}: {e}"),
            };
        }
    };

    if !smoke {
        return DoctorCheck {
            name: format!("reviewer:{}", profile.id),
            status: CheckSeverity::Ok,
            detail: version_detail,
        };
    }

    let mut smoke_profile = profile.clone();
    smoke_profile.timeout_secs = smoke_profile.timeout_secs.min(20);
    let tmp = match tempfile::Builder::new()
        .prefix("a2review-doctor-")
        .tempdir()
    {
        Ok(d) => d,
        Err(e) => {
            return DoctorCheck {
                name: format!("reviewer:{}", profile.id),
                status: CheckSeverity::Fail,
                detail: format!("{version_detail}; tempdir failed: {e}"),
            };
        }
    };
    let out = run_reviewer(&smoke_profile, "Reply with exactly: OK", tmp.path());
    if out.ok {
        DoctorCheck {
            name: format!("reviewer:{}", profile.id),
            status: CheckSeverity::Ok,
            detail: format!("{version_detail}; smoke=OK"),
        }
    } else {
        let diag = out
            .diagnostic
            .as_deref()
            .map(|d| format!(" | {d}"))
            .unwrap_or_default();
        DoctorCheck {
            name: format!("reviewer:{}", profile.id),
            status: CheckSeverity::Fail,
            detail: format!("{version_detail}; smoke FAILED: {}{diag}", out.error),
        }
    }
}

pub fn run_doctor(config_path: &Path, smoke: bool) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. Config check
    let cfg = match Config::load(config_path) {
        Ok(cfg) => {
            checks.push(DoctorCheck {
                name: "config".into(),
                status: CheckSeverity::Ok,
                detail: format!(
                    "{} (repos={}, aliases={})",
                    config_path.display(),
                    cfg.repos.len(),
                    cfg.model_aliases.len()
                ),
            });
            cfg
        }
        Err(e) => {
            checks.push(DoctorCheck {
                name: "config".into(),
                status: CheckSeverity::Fail,
                detail: format!("{}: {e}", config_path.display()),
            });
            return DoctorReport { checks };
        }
    };

    // 2. GitHub CLI auth check
    let gh = GhClient::new(&cfg.gh_bin);
    match gh.auth_status() {
        Ok(AuthStatus::LoggedIn(account)) => checks.push(DoctorCheck {
            name: "gh".into(),
            status: CheckSeverity::Ok,
            detail: format!("authenticated as {account} (bin={})", cfg.gh_bin),
        }),
        Ok(AuthStatus::LoggedOut) => checks.push(DoctorCheck {
            name: "gh".into(),
            status: CheckSeverity::Fail,
            detail: "not logged in (run `a2review auth login`)".into(),
        }),
        Ok(AuthStatus::Missing) => checks.push(DoctorCheck {
            name: "gh".into(),
            status: CheckSeverity::Fail,
            detail: format!("gh binary not found (bin={})", cfg.gh_bin),
        }),
        Err(e) => checks.push(DoctorCheck {
            name: "gh".into(),
            status: CheckSeverity::Fail,
            detail: format!("gh auth check failed: {e}"),
        }),
    }

    // 3. Enabled reviewers
    let enabled: Vec<_> = cfg.reviewers.iter().filter(|r| r.enabled).collect();
    if enabled.is_empty() {
        checks.push(DoctorCheck {
            name: "reviewers".into(),
            status: CheckSeverity::Warn,
            detail: "no enabled reviewers configured".into(),
        });
    } else {
        for profile in enabled {
            checks.push(check_reviewer(profile, smoke));
        }
    }

    // 4. State dir writability, lock status, daemon status
    let state_probe = std::fs::create_dir_all(&cfg.state_dir)
        .and_then(|()| tempfile::NamedTempFile::new_in(&cfg.state_dir));
    match state_probe {
        Ok(_) => checks.push(DoctorCheck {
            name: "state_dir".into(),
            status: CheckSeverity::Ok,
            detail: format!("writable ({})", cfg.state_dir.display()),
        }),
        Err(e) => checks.push(DoctorCheck {
            name: "state_dir".into(),
            status: CheckSeverity::Fail,
            detail: format!("not writable ({}): {e}", cfg.state_dir.display()),
        }),
    }

    let lock_path = cfg.state_dir.join("a2review.lock");
    match ProcessLock::try_acquire(&lock_path) {
        Ok(Some(_guard)) => checks.push(DoctorCheck {
            name: "lock".into(),
            status: CheckSeverity::Ok,
            detail: "available".into(),
        }),
        Ok(None) => checks.push(DoctorCheck {
            name: "lock".into(),
            status: CheckSeverity::Warn,
            detail: "busy (another a2review instance is currently running)".into(),
        }),
        Err(e) => checks.push(DoctorCheck {
            name: "lock".into(),
            status: CheckSeverity::Fail,
            detail: format!("lock check failed: {e}"),
        }),
    }

    match daemon_status() {
        Ok(status) => {
            let line = status.lines().next().unwrap_or("unknown").to_string();
            checks.push(DoctorCheck {
                name: "daemon".into(),
                status: CheckSeverity::Ok,
                detail: line,
            });
        }
        Err(e) => checks.push(DoctorCheck {
            name: "daemon".into(),
            status: CheckSeverity::Warn,
            detail: format!("daemon status check failed: {e}"),
        }),
    }

    DoctorReport { checks }
}
