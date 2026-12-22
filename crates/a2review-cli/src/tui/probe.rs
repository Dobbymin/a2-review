//! Run gh checks and service-manager I/O away from the rendering/input loop.
//! No raw gh output or account secrets cross the bounded internal result pipe.
use super::*;
use clap::ValueEnum;
use serde_json::{Value, json};
#[cfg(unix)]
use std::time::Instant;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Probe {
    Inspect,
    /// Prints one line per open PR instead of a single value.
    Prs,
    /// Whether each enabled reviewer CLI can be used.
    Reviewers,
    EnsureDaemon,
    StopDaemon,
}

impl Probe {
    pub(crate) fn execute(self, path: &Path) -> Result<Value, String> {
        if matches!(self, Self::Prs) {
            return prs::print_open_prs(path).map(|()| Value::Null);
        }
        if matches!(self, Self::Reviewers) {
            return reviewers(path);
        }
        if matches!(self, Self::StopDaemon) {
            return uninstall_daemon().map(Value::String).map_err(err);
        }
        if matches!(self, Self::EnsureDaemon) && daemon_is_active().map_err(err)? {
            return Ok(Value::Null);
        }
        let cfg = Config::load_optional(path).map_err(err)?;
        let auth = menu::gh_for(cfg.as_ref()).auth_status();
        if matches!(self, Self::Inspect) {
            let offer = matches!(auth, Ok(AuthStatus::LoggedOut))
                || (cfg.is_none() && matches!(auth, Ok(AuthStatus::LoggedIn(_))));
            let account = auth
                .map(|s| menu::describe_auth(&s))
                .unwrap_or_else(|e| format!("확인 실패: {e}"));
            let daemon = daemon_status().unwrap_or_else(|e| format!("확인 실패: {e}"));
            return Ok(json!([
                state::clean(&account),
                state::clean(daemon.lines().next().unwrap_or("unknown")),
                offer
            ]));
        }
        let auth = auth.map_err(err)?;
        let cfg = menu::review_config(cfg.as_ref(), Some(&auth))?;
        let exe = std::env::current_exe().map_err(err)?;
        install_daemon(&exe, path, cfg.poll_interval_secs.max(15))
            .map(Value::String)
            .map_err(err)
    }
}

/// The result must fit one 4,096-byte line, so long details are cut.
fn reviewers(path: &Path) -> Result<Value, String> {
    let Some(cfg) = Config::load_optional(path).map_err(err)? else {
        return Ok(json!([]));
    };
    let checks = std::thread::scope(|scope| {
        let running: Vec<_> = cfg
            .reviewers
            .iter()
            .filter(|r| r.enabled)
            .take(10)
            .map(|r| (r, scope.spawn(|| check_reviewer(r, false, &cfg.state_dir))))
            .collect();
        running
            .into_iter()
            .filter_map(|(r, check)| {
                let check = check.join().ok()?;
                let detail: String = state::clean(&check.detail).chars().take(120).collect();
                Some(json!([r.id, check.status, detail]))
            })
            .collect()
    });
    Ok(Value::Array(checks))
}

pub(super) enum After {
    Inspect(bool),
    Reviewers,
    /// Automatic review was switched on (or off).
    Daemon(bool),
}

pub(super) struct Pending {
    pub after: After,
    #[cfg(unix)]
    capture: Capture,
    #[cfg(unix)]
    started: Instant,
    #[cfg(unix)]
    payload: Option<String>,
    #[cfg(unix)]
    failure_hint: Option<String>,
    #[cfg(not(unix))]
    result: Option<Result<Value, String>>,
}

impl Pending {
    pub(super) fn start(path: &Path, probe: Probe, after: After) -> Result<Self, String> {
        #[cfg(unix)]
        {
            let mut cmd = Command::new(std::env::current_exe().map_err(err)?);
            cmd.arg("--config").arg(path).arg("tui-probe").arg(
                probe
                    .to_possible_value()
                    .expect("all probe variants are named")
                    .get_name(),
            );
            Self::spawn(cmd, after)
        }
        #[cfg(not(unix))]
        Ok(Self {
            after,
            result: Some(probe.execute(path)),
        })
    }

    #[cfg(unix)]
    fn spawn(cmd: Command, after: After) -> Result<Self, String> {
        Ok(Self {
            after,
            capture: Capture::spawn(cmd, None)?,
            started: Instant::now(),
            payload: None,
            failure_hint: None,
        })
    }

    pub(super) fn poll(&mut self) -> Option<Result<Value, String>> {
        #[cfg(unix)]
        {
            if self.started.elapsed() >= Duration::from_secs(30) {
                return Some(Err(
                    "GitHub 또는 데몬 상태 확인 시간 초과. 실행 상태를 확인하세요.".into(),
                ));
            }
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let done = self.capture.poll(&mut stdout, &mut stderr);
            if let Some(line) = stdout.into_iter().rfind(|line| !line.trim().is_empty()) {
                self.payload = Some(line);
            }
            if let Some(line) = stderr.into_iter().rfind(|line| !line.trim().is_empty()) {
                self.failure_hint = Some(line);
            }
            match done {
                Ok(false) => None,
                Ok(true) => {
                    Some(serde_json::from_str(self.payload.as_deref().unwrap_or("")).map_err(err))
                }
                Err(e) => Some(Err(match self.failure_hint.take() {
                    Some(hint) => format!("{e}: {hint}"),
                    None => e,
                })),
            }
        }
        #[cfg(not(unix))]
        self.result.take()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn output(script: &str) -> Result<Value, String> {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        let mut probe = Pending::spawn(cmd, After::Inspect(false)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(value) = probe.poll() {
                return value;
            }
            assert!(Instant::now() < deadline, "fixture probe did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn only_stdout_can_supply_a_successful_probe_payload() {
        let result = output(r#"printf '%s\n' '{"ok":true}'; printf '%s\n' '{"ok":false}' >&2"#);
        assert_eq!(result.unwrap(), json!({"ok":true}));
        assert!(output(r#"printf '%s\n' '{"ok":true}' >&2"#).is_err());
    }

    #[test]
    fn failed_probe_uses_stderr_only_as_diagnostic() {
        let error =
            output("printf 'no-newline diagnostic' >&2; printf 'not a hint'; exit 7").unwrap_err();
        assert!(error.contains("exit status: 7"), "{error}");
        assert!(error.ends_with("no-newline diagnostic"), "{error}");
        assert!(!error.contains("not a hint"), "{error}");
    }
}
