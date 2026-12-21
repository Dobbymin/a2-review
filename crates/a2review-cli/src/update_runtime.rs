use std::fs::File;
use std::path::Path;
use std::process::ExitCode;

#[cfg(unix)]
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) const REJECTED_UPDATE_PREFIX: &str = "A2REVIEW_REJECTED_UPDATE=";

pub(crate) struct RunningBinary {
    #[cfg(unix)]
    installed: Option<(PathBuf, (u64, u64))>,
}

impl RunningBinary {
    pub(crate) fn capture() -> Self {
        Self {
            #[cfg(unix)]
            installed: std::env::current_exe().ok().and_then(|path| {
                let path = path.canonicalize().ok()?;
                let uid = unsafe { libc::geteuid() };
                let parent = fs::metadata(path.parent()?).ok()?;
                let binary = fs::metadata(&path).ok()?;
                if path.file_name()? != OsStr::new("a2review")
                    || parent.uid() != uid
                    || parent.mode() & 0o022 != 0
                    || binary.uid() != uid
                    || binary.mode() & 0o7022 != 0
                {
                    return None;
                }
                #[cfg(target_os = "linux")]
                let binary = fs::metadata("/proc/self/exe").ok()?;
                Some((path, (binary.dev(), binary.ino())))
            }),
        }
    }

    pub(crate) fn replaced(&self) -> bool {
        self.current_replacement().is_some()
    }

    fn current_replacement(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        if let Some((path, original)) = &self.installed
            && let Ok(current) = installed_identity(path)
            && current != *original
        {
            return Some(current);
        }
        None
    }

    pub(crate) fn replacement_generation(&self) -> Option<String> {
        self.current_replacement()
            .map(|(device, inode)| format!("{device}:{inode}"))
    }

    pub(crate) fn ready_replacement(&self) -> bool {
        #[cfg(unix)]
        if self.replaced()
            && let Some((path, _)) = &self.installed
            && let Ok(lock) = review_lock(path)
            && lock.try_lock_shared().is_ok()
        {
            return self.replaced();
        }
        false
    }

    pub(crate) fn generation(&self) -> Option<String> {
        #[cfg(unix)]
        if let Some((_, (dev, ino))) = &self.installed {
            return Some(format!("{dev}:{ino}"));
        }
        None
    }

    pub(crate) fn matches_tui_parent(&self) -> bool {
        std::env::var("A2REVIEW_TUI_GENERATION")
            .map(|expected| self.generation().as_deref() == Some(expected.as_str()))
            .unwrap_or(true)
    }

    /// The outer option distinguishes an update in progress from an install
    /// that the self-updater is not allowed to manage.
    pub(crate) fn admit_review(&self) -> Result<Option<Option<File>>, String> {
        #[cfg(unix)]
        if let Some((path, original)) = &self.installed {
            let lock = review_lock(path).map_err(|e| e.to_string())?;
            let migration = path
                .parent()
                .expect("installation parent")
                .join(".a2review-install.lock/installing");
            match lock.try_lock_shared() {
                Ok(())
                    if !migration.exists()
                        && installed_identity(path).ok().as_ref() == Some(original) =>
                {
                    return Ok(Some(Some(lock)));
                }
                Ok(()) | Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(e.to_string()),
            }
        }
        Ok(Some(None))
    }

    pub(crate) fn relaunch(&self, resume: Option<&str>) -> Result<ExitCode, String> {
        #[cfg(unix)]
        if let Some((path, _)) = &self.installed {
            let lock = review_lock(path).map_err(|e| e.to_string())?;
            lock.lock_shared().map_err(|e| e.to_string())?;
            if !self.replaced() {
                return Err("Update was rolled back before the restart.".into());
            }
            let mut command = Command::new(path);
            command.args(std::env::args_os().skip(1));
            command.env_remove("A2REVIEW_RESUME_STREAM");
            if let Some(resume) = resume {
                command.env("A2REVIEW_RESUME_STREAM", resume);
            }
            return Err(format!("Could not restart A2Review: {}", command.exec()));
        }
        let _ = resume;
        Err("Safe relaunch is unavailable.".into())
    }
}

#[cfg(unix)]
fn installed_identity(path: &Path) -> io::Result<(u64, u64)> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "Installed executable changed type or owner",
        ));
    }
    Ok((m.dev(), m.ino()))
}

#[cfg(unix)]
fn review_lock(path: &Path) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing install directory"))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(parent.join(".a2review-running.lock"))?;
    let meta = lock.metadata()?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return Err(io::Error::other("Unsafe A2Review lock file"));
    }
    Ok(lock)
}

#[cfg(unix)]
fn wait_for_reviews(
    path: &Path,
    state_dir: Option<&Path>,
    until: Instant,
) -> Result<(File, Option<a2review_core::store::ProcessLock>), String> {
    let lock = review_lock(path).map_err(|e| e.to_string())?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(TryLockError::WouldBlock) => {
                return Err("A review is still running. No update was installed.".into());
            }
            Err(TryLockError::Error(e)) => return Err(e.to_string()),
        }
    }
    let state = if let Some(dir) = state_dir {
        let state_path = dir.join("a2review.lock");
        loop {
            match a2review_core::store::ProcessLock::try_acquire(&state_path)
                .map_err(|e| e.to_string())?
            {
                Some(guard) => break Some(guard),
                None if Instant::now() < until => thread::sleep(Duration::from_millis(100)),
                None => return Err("A review is still running. No update was installed.".into()),
            }
        }
    } else {
        None
    };
    Ok((lock, state))
}

pub(crate) fn probe(config: &Path) -> Result<(), String> {
    let cfg = a2review_core::config::Config::load_optional(config).map_err(|e| e.to_string())?;
    let Some(cfg) = cfg else {
        return Ok(());
    };
    let file = match std::fs::File::open(cfg.state_dir.join("state.json")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let data: a2review_core::store::StateData =
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    if data.schema_version != a2review_core::model::SCHEMA_VERSION {
        return Err("New version cannot read the existing review state schema".into());
    }
    Ok(())
}

#[cfg(unix)]
fn check_start(binary: &Path, config: &Path, previous_mask: libc::sigset_t) -> Result<(), String> {
    check_start_with_timeout(binary, config, previous_mask, Duration::from_secs(5))
}

#[cfg(unix)]
fn check_start_with_timeout(
    binary: &Path,
    config: &Path,
    previous_mask: libc::sigset_t,
    timeout: Duration,
) -> Result<(), String> {
    let mut command = Command::new(binary);
    crate::update::restore_probe_signal_mask(&mut command, previous_mask);
    let mut child = command
        .arg("--config")
        .arg(config)
        .arg("update-probe")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!(
                    "Configuration compatibility check failed ({status})"
                ));
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            other => {
                // SIGKILL cannot be masked by this child or its launcher.
                let _ = child.kill();
                let _ = child.wait();
                return Err(match other {
                    Err(e) => e.to_string(),
                    _ => "Configuration compatibility check timed out".into(),
                });
            }
        }
    }
}

#[cfg(unix)]
struct FinishInstall(libc::sigset_t);

#[cfg(unix)]
impl FinishInstall {
    fn defer_shutdown() -> io::Result<Self> {
        // SAFETY: pthread_sigmask receives initialized signal sets on the
        // calling thread. Other process-group members keep their own masks.
        unsafe {
            let mut blocked = std::mem::zeroed();
            let mut old = std::mem::zeroed();
            libc::sigemptyset(&mut blocked);
            for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
                libc::sigaddset(&mut blocked, signal);
            }
            let result = libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut old);
            if result == 0 {
                Ok(Self(old))
            } else {
                Err(io::Error::from_raw_os_error(result))
            }
        }
    }
}

#[cfg(unix)]
impl Drop for FinishInstall {
    fn drop(&mut self) {
        // SAFETY: this restores the same thread's prior mask.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
    }
}

#[cfg(unix)]
fn update_message(mut output: impl Write, message: std::fmt::Arguments<'_>) {
    // The TUI may have closed its capture after a terminal hangup. Status
    // output must never interrupt installation or turn success into failure.
    let _ = writeln!(output, "{message}");
}

#[cfg(unix)]
pub(crate) fn run_update(config: &Path) -> Result<(), String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| e.to_string())?;
    let cfg = a2review_core::config::Config::load_optional(config).map_err(|e| e.to_string())?;
    let Some(next) = crate::update::prepare_update(&exe, env!("CARGO_PKG_VERSION"))
        .map_err(|e| e.to_string())?
    else {
        update_message(
            io::stdout().lock(),
            format_args!(
                "A2Review {} is already up to date.",
                env!("CARGO_PKG_VERSION")
            ),
        );
        return Ok(());
    };
    update_message(
        io::stderr().lock(),
        format_args!(
            "Verified A2Review {}. Waiting for active reviews to finish.",
            next.version()
        ),
    );
    let guard = wait_for_reviews(
        next.target(),
        cfg.as_ref().map(|cfg| cfg.state_dir.as_path()),
        Instant::now() + Duration::from_secs(30),
    )?;
    // The updater owns the transaction on this thread. Do not deliver a
    // terminal signal until the binary and lock cleanup have both completed.
    // The plain menu's Ctrl+C helper increments a counter, not a termination
    // flag; HUP and TERM are blocked in that helper from thread creation.
    let installing = FinishInstall::defer_shutdown().map_err(|e| e.to_string())?;
    let result = install_prepared(next, &exe, config, installing.0);
    drop(guard);
    drop(installing);
    result
}

#[cfg(unix)]
fn install_prepared(
    mut next: crate::update::PreparedUpdate,
    exe: &Path,
    config: &Path,
    previous_mask: libc::sigset_t,
) -> Result<(), String> {
    next.activate().map_err(|e| e.to_string())?;
    let version = next.version().to_owned();
    // Check the installed path, not only the staged file. It has already been
    // verified and run successfully in the private staging directory.
    let check = crate::update::verify_installed(exe, &version, previous_mask)
        .map_err(|e| e.to_string())
        .and_then(|()| check_start(exe, config, previous_mask));
    if let Err(error) = check {
        if let Err(rollback) = next.rollback() {
            if std::env::var_os("A2REVIEW_TUI_UPDATE").is_some()
                && let Some(rejected) = next.activated_generation()
            {
                update_message(
                    io::stderr().lock(),
                    format_args!("{REJECTED_UPDATE_PREFIX}{rejected}"),
                );
            }
            return Err(format!(
                "Could not start A2Review {version}: {error}; rollback failed: {rollback}"
            ));
        }
        return Err(format!(
            "Could not start A2Review {version}: {error}. Restored the previous version."
        ));
    }
    next.finish().map_err(|e| e.to_string())?;
    update_message(
        io::stdout().lock(),
        format_args!(
            "Updated A2Review to {version}. Active watch sessions reload at a safe boundary; scheduled daemon runs use the new binary."
        ),
    );
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn run_update(_: &Path) -> Result<(), String> {
    Err("Updates are supported on Apple Silicon macOS, Linux x86_64, and Linux ARM64.".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn install_defers_shutdown_and_restores_the_thread_mask() {
        fn signals() -> [bool; 3] {
            // SAFETY: a null new mask reads into initialized old mask storage.
            unsafe {
                let mut mask = std::mem::zeroed();
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask),
                    0
                );
                [libc::SIGHUP, libc::SIGTERM, libc::SIGINT]
                    .map(|signal| libc::sigismember(&mask, signal) == 1)
            }
        }
        let before = signals();
        let installing = FinishInstall::defer_shutdown().unwrap();
        assert_eq!(signals(), [true; 3]);
        drop(installing);
        assert_eq!(signals(), before);
    }

    #[test]
    fn closed_output_pipes_do_not_interrupt_update_messages() {
        let (reader, mut writer) = io::pipe().unwrap();
        drop(reader);
        assert_eq!(
            writer.write_all(b"test").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        update_message(&mut writer, format_args!("Waiting for active reviews"));
        update_message(&mut writer, format_args!("Updated A2Review"));
    }

    #[test]
    fn probe_resumes_the_original_mask_and_timeout_still_kills() {
        use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};

        let installing = FinishInstall::defer_shutdown().unwrap();
        // SAFETY: initialize a valid, explicitly unblocked signal set for
        // the subprocess fixture, independent of the test runner's mask.
        let unblocked = unsafe {
            let mut mask = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            mask
        };
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "kill -TERM $$; exit 42"]);
        crate::update::restore_probe_signal_mask(&mut command, unblocked);
        assert_eq!(command.status().unwrap().signal(), Some(libc::SIGTERM));

        let fixture = tempfile::tempdir().unwrap();
        let script = fixture.path().join("probe");
        fs::write(&script, "#!/bin/sh\nexec /bin/sleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let start = Instant::now();
        let timeout = check_start_with_timeout(
            &script,
            fixture.path(),
            installing.0,
            Duration::from_millis(50),
        );
        assert!(timeout.unwrap_err().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn replaced_binary_cannot_start_a_review() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a2review");
        let replacement = dir.path().join("verified");
        fs::write(&path, b"old").unwrap();
        fs::write(&replacement, b"new").unwrap();
        let original = installed_identity(&path).unwrap();
        let backup = dir.path().join("previous");
        fs::hard_link(&path, &backup).unwrap();
        let running = RunningBinary {
            installed: Some((path.clone(), original)),
        };
        assert!(running.admit_review().unwrap().is_some());
        fs::rename(replacement, &path).unwrap();
        let updating = review_lock(&running.installed.as_ref().unwrap().0).unwrap();
        updating.try_lock().unwrap();
        assert!(!running.ready_replacement());
        drop(updating);
        assert!(running.ready_replacement());
        assert!(running.admit_review().unwrap().is_none());

        // Restore the exact old inode, as PreparedUpdate::rollback does.
        let failed = running.replacement_generation().unwrap();
        fs::hard_link(&path, dir.path().join("rejected")).unwrap();
        fs::rename(backup, &path).unwrap();
        assert!(running.replacement_generation().is_none());
        assert!(running.admit_review().unwrap().is_some());
        fs::write(&path, b"old").unwrap();
        let verified = dir.path().join("external-verified");
        fs::write(&verified, b"external newer release").unwrap();
        fs::rename(verified, &path).unwrap();
        assert_ne!(
            running.replacement_generation().as_deref(),
            Some(failed.as_str())
        );
        assert!(running.ready_replacement());
    }

    #[test]
    fn busy_review_prevents_activation_and_lock_releases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a2review");
        let running = review_lock(&path).unwrap();
        running.try_lock_shared().unwrap();
        assert!(wait_for_reviews(&path, None, Instant::now()).is_err());
        drop(running);
        let exclusive = wait_for_reviews(&path, None, Instant::now()).unwrap();
        assert!(matches!(
            review_lock(&path).unwrap().try_lock_shared(),
            Err(TryLockError::WouldBlock)
        ));
        drop(exclusive);
        assert!(review_lock(&path).unwrap().try_lock_shared().is_ok());
    }
}
