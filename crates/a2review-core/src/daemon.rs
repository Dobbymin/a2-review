use crate::config::home_dir;
use crate::{A2ReviewError, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{fs, io};

pub const LAUNCHD_LABEL: &str = "io.a2review.daemon";

pub fn launchd_plist_path() -> PathBuf {
    home_dir()
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

pub fn render_launchd_plist(
    bin_path: &Path,
    config_path: &Path,
    interval_secs: u64,
) -> Result<String> {
    let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    render_launchd_plist_with_env(bin_path, config_path, interval_secs, &home_dir(), &path_env)
}

fn render_launchd_plist_with_env(
    bin_path: &Path,
    config_path: &Path,
    interval_secs: u64,
    home: &Path,
    path_env: &str,
) -> Result<String> {
    let bin_path = xml_text(daemon_path(bin_path)?)?;
    let config_path = xml_text(daemon_path(config_path)?)?;
    let log_dir = xml_text(daemon_path(&home.join("Library").join("Logs"))?)?;
    let home = xml_text(daemon_path(home)?)?;
    let path_env = xml_text(path_env)?;
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin_path}</string>
    <string>--config</string>
    <string>{config_path}</string>
    <string>watch</string>
    <string>--once</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>HOME</key>
    <string>{home}</string>
    <key>PATH</key>
    <string>{path_env}</string>
  </dict>
  <key>StartInterval</key>
  <integer>{interval_secs}</integer>
  <key>RunAtLoad</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{log_dir}/a2review.log</string>
  <key>StandardErrorPath</key>
  <string>{log_dir}/a2review.error.log</string>
</dict>
</plist>
"#
    ))
}

fn daemon_path(path: &Path) -> Result<&str> {
    if !path.is_absolute() {
        return Err(A2ReviewError::Daemon(
            "Daemon paths must be absolute".into(),
        ));
    }
    let text = path
        .to_str()
        .ok_or_else(|| A2ReviewError::Daemon("Daemon paths must be valid UTF-8".into()))?;
    if text.chars().any(char::is_control) {
        return Err(A2ReviewError::Daemon(
            "Daemon paths cannot contain control characters".into(),
        ));
    }
    Ok(text)
}

fn xml_text(value: &str) -> Result<String> {
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
    {
        return Err(A2ReviewError::Daemon(
            "LaunchAgent strings contain unsupported XML characters".into(),
        ));
    }
    Ok(value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;"))
}

fn systemd_path_body(path: &str) -> String {
    path.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

fn render_systemd_service(bin_path: &Path, config_path: &Path) -> Result<String> {
    let bin = daemon_path(bin_path)?;
    // systemd rejects these characters in the resolved executable name, even
    // when quoting allowed them through tokenization. They are fine in argv.
    if bin.contains(['\'', '"', '\\']) {
        return Err(A2ReviewError::Daemon(
            "systemd executable paths cannot contain quotes or backslashes".into(),
        ));
    }
    let bin = systemd_path_body(bin);
    let config = systemd_path_body(daemon_path(config_path)?);
    // Quote each path as a whole argument. The executable's ':' prefix
    // disables environment interpolation (including '$' in either path).
    Ok(format!(
        "[Unit]\nDescription=A2Review cross-model PR reviewer\n\n[Service]\nType=oneshot\nExecStart=\":{bin}\" --config \"{config}\" watch --once\n"
    ))
}

pub fn install_daemon(bin_path: &Path, config_path: &Path, interval_secs: u64) -> Result<String> {
    if cfg!(target_os = "macos") {
        let config_path = config_path.canonicalize()?;
        let plist = render_launchd_plist(bin_path, &config_path, interval_secs)?;
        let plist_path = launchd_plist_path();
        if let Some(parent) = plist_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir_all(home_dir().join("Library").join("Logs"))?;
        fs::write(&plist_path, plist)?;
        let (domain, _) = launchd_scope()?;
        let _ = Command::new("launchctl")
            .args(["bootout", &domain])
            .arg(&plist_path)
            .output();
        let boot = Command::new("launchctl")
            .args(["bootstrap", &domain])
            .arg(&plist_path)
            .output()?;
        if !boot.status.success() {
            return Err(A2ReviewError::Daemon(
                String::from_utf8_lossy(&boot.stderr).trim().to_string(),
            ));
        }
        Ok(format!(
            "Installed and loaded macOS LaunchAgent at {}",
            plist_path.display()
        ))
    } else if cfg!(target_os = "linux") {
        let config_path = config_path.canonicalize()?;
        let service = render_systemd_service(bin_path, &config_path)?;
        let unit_dir = home_dir().join(".config").join("systemd").join("user");
        fs::create_dir_all(&unit_dir)?;
        let timer = format!(
            "[Unit]\nDescription=A2Review periodic poll timer\n\n[Timer]\nOnBootSec=30s\nOnUnitActiveSec={interval_secs}s\n\n[Install]\nWantedBy=timers.target\n"
        );
        fs::write(unit_dir.join("a2review.service"), service)?;
        fs::write(unit_dir.join("a2review.timer"), timer)?;
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
        let en = Command::new("systemctl")
            .args(["--user", "enable", "--now", "a2review.timer"])
            .output()?;
        if !en.status.success() {
            return Err(A2ReviewError::Daemon(
                String::from_utf8_lossy(&en.stderr).trim().to_string(),
            ));
        }
        Ok(format!(
            "Installed and enabled systemd user timer in {}",
            unit_dir.display()
        ))
    } else {
        Err(A2ReviewError::Daemon(
            "Daemon install is currently supported on macOS (launchd) and Linux (systemd --user)"
                .into(),
        ))
    }
}

pub fn uninstall_daemon() -> Result<String> {
    if cfg!(target_os = "macos") {
        let (_, target) = launchd_scope()?;
        let loaded = launchd_status(&target)?.is_some();
        if loaded {
            let out = manager_output(Command::new("launchctl").args(["bootout", &target]))?;
            if !out.status.success() && launchd_status(&target)?.is_some() {
                return Err(manager_error("launchctl bootout", &out));
            }
        }
        let path = launchd_plist_path();
        if remove_if_present(&path)? || loaded {
            Ok(format!("Stopped and uninstalled {LAUNCHD_LABEL}"))
        } else {
            Ok("Daemon is already stopped and uninstalled".into())
        }
    } else if cfg!(target_os = "linux") {
        let timer = systemd_status("a2review.timer")?;
        if timer.present() {
            systemctl(&["disable", "--now", "a2review.timer"])?;
        }

        // Disabling the timer doesn't stop a review already triggered by it.
        // Check the service after disabling the timer, not before.
        let service = systemd_status("a2review.service")?;
        if service.running() {
            systemctl(&["stop", "a2review.service"])?;
        }

        let unit_dir = home_dir().join(".config").join("systemd").join("user");
        let removed_timer = remove_if_present(&unit_dir.join("a2review.timer"))?;
        let removed_service = remove_if_present(&unit_dir.join("a2review.service"))?;
        if timer.present() || service.present() || removed_timer || removed_service {
            systemctl(&["daemon-reload"])?;
            Ok("Stopped and uninstalled systemd user units".into())
        } else {
            Ok("Daemon is already stopped and uninstalled".into())
        }
    } else {
        Err(A2ReviewError::Daemon("Unsupported OS".into()))
    }
}

pub fn daemon_is_active() -> Result<bool> {
    if cfg!(target_os = "macos") {
        let (_, target) = launchd_scope()?;
        Ok(launchd_status(&target)?.is_some())
    } else if cfg!(target_os = "linux") {
        Ok(systemd_status("a2review.timer")?.running())
    } else {
        Err(A2ReviewError::Daemon("Unsupported OS".into()))
    }
}

pub fn daemon_status() -> Result<String> {
    if cfg!(target_os = "macos") {
        let (_, target) = launchd_scope()?;
        if let Some(status) = launchd_status(&target)? {
            let summary = status
                .lines()
                .filter(|line| {
                    line.contains("state =")
                        || line.contains("runs =")
                        || line.contains("last exit code")
                        || line.contains("run interval")
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(format!("loaded ({LAUNCHD_LABEL})\n{summary}"))
        } else {
            Ok(format!("not loaded ({LAUNCHD_LABEL})"))
        }
    } else if cfg!(target_os = "linux") {
        let timer = systemd_status("a2review.timer")?;
        Ok(format!(
            "{} / {} (a2review.timer)",
            timer.load_state, timer.active_state
        ))
    } else {
        Ok("unsupported OS".into())
    }
}

fn remove_if_present(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn manager_output(command: &mut Command) -> Result<Output> {
    Ok(command.env("LC_ALL", "C").stdin(Stdio::null()).output()?)
}

fn manager_error(action: &str, output: &Output) -> A2ReviewError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        A2ReviewError::Daemon(format!("{action}: {}", output.status))
    } else {
        A2ReviewError::Daemon(format!("{action}: {detail}"))
    }
}

fn launchd_scope() -> Result<(String, String)> {
    let out = manager_output(Command::new("id").arg("-u"))?;
    if !out.status.success() {
        return Err(manager_error("id -u", &out));
    }
    let uid = String::from_utf8_lossy(&out.stdout);
    let uid = uid.trim();
    if uid.is_empty() || !uid.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(A2ReviewError::Daemon("id -u did not return a UID".into()));
    }
    let domain = format!("gui/{uid}");
    let target = format!("{domain}/{LAUNCHD_LABEL}");
    Ok((domain, target))
}

fn launchd_status(target: &str) -> Result<Option<String>> {
    let out = manager_output(Command::new("launchctl").args(["print", target]))?;
    parse_launchd_status(&out)
}

fn parse_launchd_status(out: &Output) -> Result<Option<String>> {
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
    }
    let unavailable = format!("Could not find service \"{LAUNCHD_LABEL}\" in domain ");
    if String::from_utf8_lossy(&out.stderr)
        .lines()
        .any(|line| line.trim_start().starts_with(&unavailable))
    {
        return Ok(None);
    }
    Err(manager_error("launchctl print", out))
}

#[derive(Debug)]
struct SystemdStatus {
    load_state: String,
    active_state: String,
}

impl SystemdStatus {
    fn present(&self) -> bool {
        self.load_state != "not-found" || self.running()
    }

    fn running(&self) -> bool {
        !matches!(self.active_state.as_str(), "inactive" | "failed")
    }
}

fn systemd_status(unit: &str) -> Result<SystemdStatus> {
    let out = manager_output(Command::new("systemctl").args([
        "--user",
        "show",
        "--property=LoadState,ActiveState",
        unit,
    ]))?;
    parse_systemd_status(&out, unit)
}

fn parse_systemd_status(out: &Output, unit: &str) -> Result<SystemdStatus> {
    let text = String::from_utf8_lossy(&out.stdout);
    let property = |name| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(key, value)| *key == name && !value.is_empty())
            .map(|(_, value)| value.to_string())
    };
    let properties = property("LoadState").zip(property("ActiveState"));
    if !out.status.success() {
        // LSB code 4 means "no such unit", but don't use that alone to
        // disregard an error. A property read can also describe absence with 0.
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        let explicitly_missing = out.status.code() == Some(4)
            && text.lines().count() == 2
            && properties
                .as_ref()
                .is_some_and(|(load, active)| load == "not-found" && active == "inactive")
            && (stderr.is_empty() || stderr == format!("Unit {unit} could not be found."));
        if !explicitly_missing {
            return Err(manager_error(&format!("systemctl show {unit}"), out));
        }
    }
    let Some((load_state, active_state)) = properties else {
        return Err(A2ReviewError::Daemon(format!(
            "systemctl show {unit}: missing load or active state"
        )));
    };
    Ok(SystemdStatus {
        load_state,
        active_state,
    })
}

fn systemctl(args: &[&str]) -> Result<Output> {
    let out = manager_output(Command::new("systemctl").arg("--user").args(args))?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(manager_error(
            &format!("systemctl {}", args.join(" ")),
            &out,
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    fn observed(exit: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(exit << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn launchctl_absence_does_not_hide_service_manager_failures() {
        let missing = observed(
            113,
            "",
            "Bad request.\nCould not find service \"io.a2review.daemon\" in domain for user gui: 501\n",
        );
        assert!(parse_launchd_status(&missing).unwrap().is_none());
        for stderr in [
            "Could not find domain for user gui: 501",
            "Permission denied",
            "Could not find service \"unrelated\" in domain for user gui: 501",
        ] {
            let error = parse_launchd_status(&observed(113, "", stderr)).unwrap_err();
            assert!(error.to_string().contains(stderr));
        }
        let waiting = observed(0, "state = not running\nrun interval = 60\n", "");
        assert!(parse_launchd_status(&waiting).unwrap().is_some());
    }

    #[test]
    fn systemd_distinguishes_absent_installed_and_running_units() {
        for (load, active, present, running) in [
            ("not-found", "inactive", false, false),
            ("loaded", "inactive", true, false),
            ("loaded", "failed", true, false),
            ("loaded", "active", true, true),
            ("not-found", "deactivating", true, true),
        ] {
            let out = observed(0, &format!("LoadState={load}\nActiveState={active}\n"), "");
            let state = parse_systemd_status(&out, "a2review.timer").unwrap();
            assert_eq!(state.present(), present);
            assert_eq!(state.running(), running);
        }
        let incomplete = observed(0, "LoadState=not-found\n", "");
        assert!(parse_systemd_status(&incomplete, "a2review.timer").is_err());
        let denied = observed(1, "", "Failed to connect to bus: Permission denied");
        assert!(
            manager_error("systemctl show a2review.timer", &denied)
                .to_string()
                .contains("Permission denied")
        );
    }
    #[test]
    fn systemd_code_four_requires_explicit_absence_without_other_errors() {
        let unit = "a2review.timer";
        let missing = "LoadState=not-found\nActiveState=inactive\n";
        for stderr in ["", "Unit a2review.timer could not be found.\n"] {
            let absent = parse_systemd_status(&observed(4, missing, stderr), unit).unwrap();
            assert!(!absent.present());
        }
        for out in [
            observed(1, missing, ""),
            observed(4, "", "Failed to connect to bus: Permission denied"),
            observed(4, "LoadState=not-found\n", ""),
            observed(4, "LoadState=not-found\nActiveState=active\n", ""),
            observed(4, missing, "Failed to connect to bus: Permission denied"),
            observed(4, missing, "Unit a2review.service could not be found.\n"),
        ] {
            assert!(parse_systemd_status(&out, unit).is_err());
        }
    }

    #[test]
    fn daemon_renderers_preserve_spaces_and_literal_path_characters() {
        let bin = Path::new("/opt/Test & Tools/a2review-$release%");
        let config = Path::new(r#"/a2 projects/it's ${HOME}%path\with"quote".toml"#);
        let service = render_systemd_service(bin, config).unwrap();
        assert!(service.lines().any(|line| {
            line == r#"ExecStart=":/opt/Test & Tools/a2review-$release%%" --config "/a2 projects/it's ${HOME}%%path\\with\"quote\".toml" watch --once"#
        }));

        let plist = render_launchd_plist_with_env(
            bin,
            config,
            60,
            Path::new("/dev/<home>&"),
            "/usr/bin:/path<&>\"'",
        )
        .unwrap();
        for value in [
            "/opt/Test &amp; Tools/a2review-$release%",
            r#"/a2 projects/it&apos;s ${HOME}%path\with&quot;quote&quot;.toml"#,
            "/dev/&lt;home&gt;&amp;",
            "/dev/&lt;home&gt;&amp;/Library/Logs/a2review.log",
            "/dev/&lt;home&gt;&amp;/Library/Logs/a2review.error.log",
            "/usr/bin:/path&lt;&amp;&gt;&quot;&apos;",
        ] {
            assert!(plist.contains(&format!("<string>{value}</string>")));
        }
    }

    #[test]
    fn daemon_renderers_reject_unrepresentable_paths() {
        let binary = Path::new("/opt/a2review");
        let control = Path::new("/tmp/config\n[Service].toml");
        assert!(render_systemd_service(binary, control).is_err());
        assert!(
            render_launchd_plist_with_env(binary, control, 60, Path::new("/home"), "").is_err()
        );
        let config = Path::new("/tmp/config.toml");
        assert!(render_systemd_service(Path::new(r#"/bin/with"quote"#), config).is_err());
        assert!(render_systemd_service(Path::new(r"/bin/with\slash"), config).is_err());
        assert!(render_systemd_service(binary, Path::new("config.toml")).is_err());
    }
}
