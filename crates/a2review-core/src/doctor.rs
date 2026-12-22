use crate::adapters::{check_adapter_isolation, run_bounded, run_reviewer};
use crate::config::{AdapterKind, Config, ReviewerProfile};
use crate::daemon::daemon_status;
use crate::github::{AuthStatus, GhClient};
use crate::store::ProcessLock;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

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

fn safe_version_token(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    let clean: String = line
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(64)
        .collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Without `smoke` this only starts the CLI for its version and calls no model.
pub fn check_reviewer(profile: &ReviewerProfile, smoke: bool, state_dir: &Path) -> DoctorCheck {
    check_reviewer_with_timeout(profile, smoke, state_dir, VERSION_CHECK_TIMEOUT)
}

fn check_reviewer_with_timeout(
    profile: &ReviewerProfile,
    smoke: bool,
    state_dir: &Path,
    version_timeout: Duration,
) -> DoctorCheck {
    let bin = profile
        .bin
        .clone()
        .unwrap_or_else(|| format!("{:?}", profile.adapter).to_lowercase());
    let mut cmd = Command::new(&bin);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let version_detail = match run_bounded(cmd, version_timeout) {
        Ok((status, stdout, stderr)) if status.success() => {
            let token = safe_version_token(&stdout)
                .or_else(|| safe_version_token(&stderr))
                .unwrap_or_else(|| "ok".into());
            format!("bin={bin} ({token})")
        }
        Ok((status, _, _)) => {
            return DoctorCheck {
                name: format!("reviewer:{}", profile.id),
                status: CheckSeverity::Fail,
                detail: format!("{bin} --version exited with {status}"),
            };
        }
        Err(reason) => {
            return DoctorCheck {
                name: format!("reviewer:{}", profile.id),
                status: CheckSeverity::Fail,
                detail: format!("{bin} --version failed: {reason}"),
            };
        }
    };

    let mut version_detail = version_detail;
    if let Err(reason) = check_adapter_isolation(profile, state_dir) {
        // Only `--smoke` may run the AGY isolation check: it invokes the model.
        if !(smoke && profile.adapter == AdapterKind::Agy) {
            return DoctorCheck {
                name: format!("reviewer:{}", profile.id),
                status: CheckSeverity::Warn,
                detail: format!("{version_detail}; {reason} (skipped during review)"),
            };
        }
        match crate::agy_isolation::verify(profile, state_dir) {
            Ok(note) => version_detail = format!("{version_detail}; {note}"),
            Err(why) => {
                return DoctorCheck {
                    name: format!("reviewer:{}", profile.id),
                    status: CheckSeverity::Warn,
                    detail: format!(
                        "{version_detail}; isolation check failed: {why} (skipped during review)"
                    ),
                };
            }
        }
    }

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
    let out = run_reviewer(
        &smoke_profile,
        "Reply with exactly: OK",
        tmp.path(),
        state_dir,
    );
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
            checks.push(check_reviewer(profile, smoke, &cfg.state_dir));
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::config::AdapterKind;
    use crate::model::ModelFamily;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn mock_profile(bin: &Path) -> ReviewerProfile {
        ReviewerProfile {
            id: "mock".into(),
            adapter: AdapterKind::Custom,
            family: ModelFamily::Custom("test".into()),
            model: "mock-1".into(),
            bin: Some(bin.display().to_string()),
            args_template: vec![],
            timeout_secs: 5,
            enabled: true,
        }
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn version_check_times_out_for_stalled_cli() {
        let dir = tempfile::tempdir().unwrap();
        let bin = write_script(dir.path(), "slow-cli", "#!/bin/sh\nsleep 10\n");
        let check = check_reviewer_with_timeout(
            &mock_profile(&bin),
            false,
            dir.path(),
            Duration::from_millis(300),
        );
        assert_eq!(check.status, CheckSeverity::Fail);
        assert!(check.detail.contains("timed out"), "{}", check.detail);
    }

    #[test]
    fn version_check_rejects_oversized_output() {
        let dir = tempfile::tempdir().unwrap();
        let bin = write_script(dir.path(), "loud-cli", "#!/bin/sh\nprintf '%70000s' ' '\n");
        let check = check_reviewer_with_timeout(
            &mock_profile(&bin),
            false,
            dir.path(),
            Duration::from_secs(5),
        );
        assert_eq!(check.status, CheckSeverity::Fail);
        assert!(check.detail.contains("output limit"), "{}", check.detail);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn smoke_verifies_agy_isolation_before_use() {
        let bin_dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let agy = crate::agy_isolation::tests::write_script(
            bin_dir.path(),
            &crate::agy_isolation::tests::fake_agy("obey"),
        );
        let mut profile = mock_profile(&agy);
        profile.adapter = AdapterKind::Agy;
        profile.family = ModelFamily::Gemini;
        profile.timeout_secs = 30;

        let plain =
            check_reviewer_with_timeout(&profile, false, state.path(), VERSION_CHECK_TIMEOUT);
        assert_eq!(plain.status, CheckSeverity::Warn);
        assert!(plain.detail.contains("doctor --smoke"), "{}", plain.detail);

        let smoke =
            check_reviewer_with_timeout(&profile, true, state.path(), VERSION_CHECK_TIMEOUT);
        assert_eq!(smoke.status, CheckSeverity::Ok, "{}", smoke.detail);
        assert!(
            smoke.detail.contains("isolation verified"),
            "{}",
            smoke.detail
        );

        let again =
            check_reviewer_with_timeout(&profile, false, state.path(), VERSION_CHECK_TIMEOUT);
        assert_eq!(again.status, CheckSeverity::Ok, "{}", again.detail);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn smoke_keeps_agy_blocked_when_deny_rules_are_ignored() {
        let bin_dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let agy = crate::agy_isolation::tests::write_script(
            bin_dir.path(),
            &crate::agy_isolation::tests::fake_agy("ignore"),
        );
        let mut profile = mock_profile(&agy);
        profile.adapter = AdapterKind::Agy;
        profile.family = ModelFamily::Gemini;
        profile.timeout_secs = 30;
        let smoke =
            check_reviewer_with_timeout(&profile, true, state.path(), VERSION_CHECK_TIMEOUT);
        assert_eq!(smoke.status, CheckSeverity::Warn);
        assert!(
            smoke.detail.contains("isolation check failed"),
            "{}",
            smoke.detail
        );
        assert!(!crate::agy_isolation::is_verified(&profile, state.path()));
    }
}
