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
    Review,
    EnsureDaemon,
    StopDaemon,
}

impl Probe {
    pub(crate) fn execute(self, path: &Path) -> Result<Value, String> {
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
        if matches!(self, Self::EnsureDaemon) {
            let exe = std::env::current_exe().map_err(err)?;
            return install_daemon(&exe, path, cfg.poll_interval_secs.max(15))
                .map(Value::String)
                .map_err(err);
        }
        Ok(Value::Null)
    }
}

pub(super) enum After {
    Inspect(bool),
    Start(CaptureKind),
    StopDaemon,
}

pub(super) struct Pending {
    pub after: After,
    #[cfg(unix)]
    capture: Capture,
    #[cfg(unix)]
    started: Instant,
    #[cfg(unix)]
    result: Option<String>,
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
            Ok(Self {
                after,
                capture: Capture::spawn(cmd, None)?,
                started: Instant::now(),
                result: None,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {
            after,
            result: Some(probe.execute(path)),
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
            let mut lines = Vec::new();
            let done = self.capture.poll(&mut lines);
            if let Some(last) = lines.pop() {
                self.result = Some(last);
            }
            match done {
                Ok(false) => None,
                Ok(true) => {
                    Some(serde_json::from_str(self.result.as_deref().unwrap_or("")).map_err(err))
                }
                Err(e) => Some(Err(self.result.take().unwrap_or(e))),
            }
        }
        #[cfg(not(unix))]
        self.result.take()
    }
}
