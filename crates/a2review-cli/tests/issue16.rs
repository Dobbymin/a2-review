#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "test process did not reach its boundary"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn fixture(dir: &Path) -> (PathBuf, PathBuf) {
    let dir = dir.canonicalize().unwrap();
    let binary = dir.join("a2review");
    fs::copy(env!("CARGO_BIN_EXE_a2review"), &binary).unwrap();
    let config = dir.join("test.toml");
    let state_dir = dir.join("state");
    fs::write(
        &config,
        format!("state_dir = {:?}\n", state_dir.to_str().unwrap()),
    )
    .unwrap();
    (binary, config)
}

#[test]
fn foreground_watch_reexecs_replacement_with_original_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let (binary, config) = fixture(dir.path());
    let log = dir.path().join("watch.log");
    let mut process = Running(
        Command::new(&binary)
            .arg("--config")
            .arg(&config)
            .args(["watch", "--interval", "30", "--dry-run"])
            .env_remove("A2REVIEW_TUI_WATCH")
            .stdin(Stdio::null())
            .stdout(File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    wait_for(|| {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("Foreground watch started")
    });
    let replacement = dir.path().join("fixture-replacement");
    fs::write(
        &replacement,
        "#!/bin/sh\nprintf 'replacement %s\\n' \"$*\"\n",
    )
    .unwrap();
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(&replacement, &binary).unwrap();
    wait_for(|| process.0.try_wait().unwrap().is_some());
    assert!(process.0.wait().unwrap().success());
    assert!(
        fs::read_to_string(log)
            .unwrap()
            .contains("watch --interval 30 --dry-run")
    );
}

#[test]
fn update_probe_does_not_touch_configuration_or_incompatible_review_state() {
    let dir = tempfile::tempdir().unwrap();
    let (binary, config) = fixture(dir.path());
    let before = fs::read(&config).unwrap();
    let state_dir = dir.path().join("state");
    let probe = || {
        Command::new(&binary)
            .arg("--config")
            .arg(&config)
            .arg("update-probe")
            .output()
            .unwrap()
    };
    assert!(probe().status.success());
    assert!(!state_dir.exists());
    fs::create_dir(&state_dir).unwrap();
    let state = state_dir.join("state.json");
    let incompatible = br#"{"schema_version":4294967295}"#;
    fs::write(&state, incompatible).unwrap();
    assert!(!probe().status.success());
    assert_eq!(fs::read(state).unwrap(), incompatible);
    assert_eq!(fs::read(config).unwrap(), before);
}
