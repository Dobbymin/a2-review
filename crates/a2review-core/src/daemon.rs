use crate::config::home_dir;
use crate::{A2ReviewError, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LAUNCHD_LABEL: &str = "io.a2review.daemon";

pub fn launchd_plist_path() -> PathBuf {
    home_dir()
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

pub fn render_launchd_plist(bin_path: &Path, config_path: &Path, interval_secs: u64) -> String {
    let home = home_dir().display().to_string();
    let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    let log_dir = home_dir().join("Library").join("Logs");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>--config</string>
    <string>{}</string>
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
  <string>{}/a2review.log</string>
  <key>StandardErrorPath</key>
  <string>{}/a2review.error.log</string>
</dict>
</plist>
"#,
        bin_path.display(),
        config_path.display(),
        log_dir.display(),
        log_dir.display()
    )
}

pub fn install_daemon(bin_path: &Path, config_path: &Path, interval_secs: u64) -> Result<String> {
    if cfg!(target_os = "macos") {
        let plist_path = launchd_plist_path();
        if let Some(parent) = plist_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            &plist_path,
            render_launchd_plist(bin_path, config_path, interval_secs),
        )?;
        let uid = Command::new("id").arg("-u").output()?;
        let uid_str = String::from_utf8_lossy(&uid.stdout).trim().to_string();
        let domain = format!("gui/{uid_str}");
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
        let unit_dir = home_dir().join(".config").join("systemd").join("user");
        fs::create_dir_all(&unit_dir)?;
        let service = format!(
            "[Unit]\nDescription=A2Review cross-model PR reviewer\n\n[Service]\nType=oneshot\nExecStart={} --config {} watch --once\n",
            bin_path.display(),
            config_path.display()
        );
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
        let plist_path = launchd_plist_path();
        let uid = Command::new("id").arg("-u").output()?;
        let uid_str = String::from_utf8_lossy(&uid.stdout).trim().to_string();
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("gui/{uid_str}")])
            .arg(&plist_path)
            .output();
        if plist_path.exists() {
            fs::remove_file(&plist_path)?;
        }
        Ok(format!("Uninstalled {}", plist_path.display()))
    } else if cfg!(target_os = "linux") {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "a2review.timer"])
            .output();
        let unit_dir = home_dir().join(".config").join("systemd").join("user");
        let _ = fs::remove_file(unit_dir.join("a2review.timer"));
        let _ = fs::remove_file(unit_dir.join("a2review.service"));
        Ok("Uninstalled systemd user units".into())
    } else {
        Err(A2ReviewError::Daemon("Unsupported OS".into()))
    }
}

pub fn daemon_status() -> Result<String> {
    if cfg!(target_os = "macos") {
        let uid = Command::new("id").arg("-u").output()?;
        let uid_str = String::from_utf8_lossy(&uid.stdout).trim().to_string();
        let out = Command::new("launchctl")
            .args(["print", &format!("gui/{uid_str}/{LAUNCHD_LABEL}")])
            .output()?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let summary = text
                .lines()
                .filter(|l| {
                    l.contains("state =")
                        || l.contains("runs =")
                        || l.contains("last exit code")
                        || l.contains("run interval")
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(format!("loaded ({LAUNCHD_LABEL})\n{summary}"))
        } else {
            Ok(format!("not loaded ({LAUNCHD_LABEL})"))
        }
    } else if cfg!(target_os = "linux") {
        let out = Command::new("systemctl")
            .args(["--user", "status", "a2review.timer", "--no-pager"])
            .output()?;
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        Ok("unsupported OS".into())
    }
}
