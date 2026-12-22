use std::path::Path;

#[cfg(unix)]
use std::{
    io, mem,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Child, Command, Stdio},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicI32, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

pub struct Streams {
    #[cfg(unix)]
    interrupts: Arc<AtomicU64>,
}

impl Streams {
    pub fn new() -> Result<Self, String> {
        #[cfg(unix)]
        {
            let interrupts = Arc::new(AtomicU64::new(0));
            let handler_counter = Arc::clone(&interrupts);
            register_interrupt(move || {
                handler_counter.fetch_add(1, Ordering::Relaxed);
            })
            .map_err(|e| format!("could not register Ctrl+C handler: {e}"))?;
            Ok(Self { interrupts })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    #[cfg(unix)]
    pub fn watch(&self, config: &Path) -> Result<(), String> {
        self.run_watch(config, &[])
    }

    #[cfg(unix)]
    pub fn watch_once(&self, config: &Path, dry_run: bool) -> Result<(), String> {
        let args: &[_] = if dry_run {
            &["--once", "--dry-run"]
        } else {
            &["--once"]
        };
        self.run_watch(config, args)
    }

    #[cfg(unix)]
    fn run_watch(&self, config: &Path, args: &[&str]) -> Result<(), String> {
        // Drop after the owned child group and its private temp files are gone.
        let _signals = ShutdownSignals::install().map_err(|e| e.to_string())?;
        let generation = self.interrupts.load(Ordering::Relaxed);
        let (mut command, temp) = own_command(config)?;
        command.arg("watch").args(args);
        let outcome = self.run(command, generation, "review", "검토를 중단했습니다.");
        let cleanup = temp
            .close()
            .map_err(|e| format!("could not remove private watch temp directory: {e}"));
        outcome.and(cleanup)
    }

    // Background services and process-group cancellation are Unix features.
    // Preserve the original foreground workflows elsewhere instead of disabling
    // one-shot, dry-run and watch on platforms without Unix process groups.
    #[cfg(not(unix))]
    pub fn watch(&self, path: &Path) -> Result<(), String> {
        crate::run_watch_loop(path, false, None, None, false, false).map(|_| ())
    }

    #[cfg(not(unix))]
    pub fn watch_once(&self, path: &Path, dry_run: bool) -> Result<(), String> {
        crate::run_watch_loop(path, true, None, None, dry_run, false).map(|_| ())
    }

    pub fn daemon_logs(&self) -> Result<(), String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _signals = ShutdownSignals::install().map_err(|e| e.to_string())?;
            let generation = self.interrupts.load(Ordering::Relaxed);
            let command = log_command()?;
            println!("백그라운드 데몬 로그 (Ctrl+C로 로그만 닫기)");
            self.run(
                command,
                generation,
                "daemon log stream",
                "로그 보기를 닫았습니다. 데몬은 계속 실행됩니다.",
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        Err("Daemon logs are supported only on macOS and Linux.".into())
    }

    #[cfg(unix)]
    fn run(
        &self,
        mut command: Command,
        generation: u64,
        description: &str,
        on_interrupt: &str,
    ) -> Result<(), String> {
        if let Some(reason) = stop_reason(&self.interrupts, generation, &SHUTDOWN_SIGNAL) {
            if reason == StreamExit::Interrupted {
                println!("{on_interrupt}");
            }
            return Ok(());
        }
        // Only the menu's foreground process group receives the terminal's
        // Ctrl+C. The work (including its subprocesses) or log stream belongs
        // to a separate group and cannot read the menu's input.
        let child = command
            .process_group(0)
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start {description}: {e}"))?;
        match wait_for_stream(child, &self.interrupts, generation, &SHUTDOWN_SIGNAL)
            .map_err(|e| format!("{description}: {e}"))?
        {
            StreamExit::Finished | StreamExit::Shutdown => Ok(()),
            StreamExit::Interrupted => {
                if SHUTDOWN_SIGNAL.load(Ordering::Relaxed) == 0 {
                    println!("{on_interrupt}");
                }
                Ok(())
            }
        }
    }
}

mod capture;
pub(crate) use capture::{Capture, sanitize_line};

#[cfg(unix)]
/// This program with a private temporary directory, for `watch` or `review`.
fn own_command(config: &Path) -> Result<(Command, tempfile::TempDir), String> {
    let bin = std::env::current_exe().map_err(|e| e.to_string())?;
    // If the child is interrupted inside an adapter, its prompt file need not
    // survive. Keep it (and other temporary files) private to this run.
    let temp = tempfile::Builder::new()
        .prefix("a2review-watch-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| format!("could not create private watch temp directory: {e}"))?;
    let mut command = Command::new(bin);
    command
        .arg("--config")
        .arg(config)
        .env("TMPDIR", temp.path());
    Ok((command, temp))
}

#[cfg(unix)]
fn log_command() -> Result<Command, String> {
    #[cfg(target_os = "macos")]
    let command = {
        let mut cmd = Command::new("tail");
        cmd.args(["-n", "20", "-F"]).arg(
            a2review_core::config::home_dir()
                .join("Library")
                .join("Logs")
                .join("a2review.log"),
        );
        cmd
    };
    #[cfg(target_os = "linux")]
    let command = {
        let mut cmd = Command::new("journalctl");
        cmd.args([
            "--user",
            "--unit=a2review.service",
            "--no-pager",
            "-n",
            "20",
            "-f",
        ]);
        cmd
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        Ok(command)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err("Daemon logs are supported only on macOS and Linux.".into())
}

#[cfg(unix)]
const SHUTDOWN_SIGNALS: [libc::c_int; 2] = [libc::SIGTERM, libc::SIGHUP];

#[cfg(unix)]
static SHUTDOWN_SIGNAL: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn note_shutdown(signal: libc::c_int) {
    // Lock-free, no I/O or allocation. Preserve the first termination reason.
    let _ = SHUTDOWN_SIGNAL.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
}

#[cfg(unix)]
fn register_interrupt(handler: impl FnMut() + Send + 'static) -> Result<(), String> {
    // The ctrlc callback thread inherits its creator's mask. Keep TERM/HUP
    // delivery on the menu thread, so no handler can still be running on the
    // helper while the scope restores the dispositions and checks the flag.
    // SAFETY: initialize a POSIX signal set; all pointers refer to live values.
    let (set, mut previous) = unsafe {
        let mut set: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in SHUTDOWN_SIGNALS {
            libc::sigaddset(&mut set, signal);
        }
        (set, mem::zeroed())
    };
    let mask = |how, set, old| {
        // SAFETY: callers pass valid initialized storage or a null old-set pointer.
        let code = unsafe { libc::pthread_sigmask(how, set, old) };
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code).to_string())
        }
    };
    mask(libc::SIG_BLOCK, &set, &mut previous)?;
    let result = ctrlc::set_handler(handler).map_err(|e| e.to_string());
    mask(libc::SIG_SETMASK, &previous, ptr::null_mut())?;
    result
}

#[cfg(unix)]
pub(crate) struct ShutdownSignals {
    previous: [Option<(libc::c_int, libc::sigaction)>; 3],
}

#[cfg(unix)]
impl ShutdownSignals {
    fn install() -> io::Result<Self> {
        Self::install_for(SHUTDOWN_SIGNALS)
    }

    pub(crate) fn install_tui() -> io::Result<Self> {
        Self::install_for([libc::SIGTERM, libc::SIGHUP, libc::SIGINT])
    }

    fn install_for(signals: impl IntoIterator<Item = libc::c_int>) -> io::Result<Self> {
        SHUTDOWN_SIGNAL.store(0, Ordering::Relaxed);
        let mut guard = Self {
            previous: [None; 3],
        };
        for (slot, signal) in guard.previous.iter_mut().zip(signals) {
            // SAFETY: POSIX sigaction structure uses integer/function-pointer fields
            // and a signal set. Initialize the mask and use writable old-action storage.
            let previous = unsafe {
                let mut action: libc::sigaction = mem::zeroed();
                action.sa_sigaction = note_shutdown as *const () as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                let mut previous = mem::zeroed();
                if libc::sigaction(signal, &action, &mut previous) != 0 {
                    return Err(io::Error::last_os_error());
                }
                previous
            };
            *slot = Some((signal, previous));
        }
        Ok(guard)
    }
}

#[cfg(unix)]
impl Drop for ShutdownSignals {
    fn drop(&mut self) {
        for &(signal, ref previous) in self.previous.iter().rev().flatten() {
            // SAFETY: the action was initialized by sigaction for this signal.
            unsafe { libc::sigaction(signal, previous, ptr::null_mut()) };
        }
        let signal = SHUTDOWN_SIGNAL.load(Ordering::Relaxed);
        if signal != 0 {
            // The caller has now reaped its child and removed private temporary
            // files. Keep standard Unix exit status instead of returning to menu.
            // SAFETY: the handler stores only the installed POSIX signals.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
            }
            std::process::exit(128 + signal);
        }
    }
}

pub(crate) fn shutdown_requested() -> bool {
    #[cfg(unix)]
    {
        SHUTDOWN_SIGNAL.load(Ordering::Relaxed) != 0
    }
    #[cfg(not(unix))]
    false
}

#[cfg(not(unix))]
pub(crate) struct ShutdownSignals;

#[cfg(not(unix))]
impl ShutdownSignals {
    pub(crate) fn install_tui() -> std::io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum StreamExit {
    Finished,
    Interrupted,
    Shutdown,
}

#[cfg(unix)]
fn stop_reason(
    interrupts: &AtomicU64,
    generation: u64,
    shutdown_signal: &AtomicI32,
) -> Option<StreamExit> {
    if shutdown_signal.load(Ordering::Relaxed) != 0 {
        Some(StreamExit::Shutdown)
    } else if interrupts.load(Ordering::Relaxed) != generation {
        Some(StreamExit::Interrupted)
    } else {
        None
    }
}

#[cfg(unix)]
fn wait_for_stream(
    mut child: Child,
    interrupts: &AtomicU64,
    generation: u64,
    shutdown_signal: &AtomicI32,
) -> io::Result<StreamExit> {
    loop {
        if let Some(reason) = stop_reason(interrupts, generation, shutdown_signal) {
            stop_group(&mut child)?;
            return Ok(reason);
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(StreamExit::Finished),
            Ok(Some(status)) => return Err(io::Error::other(format!("exited with {status}"))),
            Ok(None) => thread::sleep(Duration::from_millis(40)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                stop_group(&mut child)?;
                return Err(e);
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn stop_group(child: &mut Child) -> io::Result<()> {
    let pgid = i32::try_from(child.id()).map_err(io::Error::other)?;
    let terminated = signal_group(pgid, libc::SIGTERM);
    if terminated.is_ok() {
        thread::sleep(Duration::from_millis(200));
    }
    // Reap the direct child only after the last group signal. Its PID is the
    // PGID and must remain reserved until then, even if the leader exits first.
    if let Err(error) = signal_group(pgid, libc::SIGKILL) {
        // A child might exit during the grace period. Preserve the original
        // signal failure for a live child, but reap an exited leader.
        if !(cfg!(target_os = "macos")
            && error.raw_os_error() == Some(libc::EPERM)
            && child.try_wait()?.is_some())
        {
            return Err(error);
        }
    }
    child.wait()?;
    Ok(())
}

/// Finalize a leader observed exited or stopped via waitid(WNOWAIT).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn finish_group(child: &mut Child) -> io::Result<std::process::ExitStatus> {
    let pgid = i32::try_from(child.id()).map_err(io::Error::other)?;
    if let Err(error) = signal_group(pgid, libc::SIGKILL) {
        // Darwin reports EPERM when the only member is the zombie leader.
        // Reap it only if it has actually exited; do not block on a live,
        // stopped leader if the group signal failed.
        if cfg!(target_os = "macos") && error.raw_os_error() == Some(libc::EPERM) {
            return child.try_wait()?.ok_or(error);
        }
        return Err(error);
    }
    child.wait()
}

#[cfg(unix)]
fn signal_group(pgid: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    debug_assert!(pgid > 0);
    // SAFETY: no pointers are passed, and this is only called for the process
    // group created by process_group(0), with its direct child not yet reaped.
    if unsafe { libc::killpg(pgid, signal) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::sync::mpsc;

    #[test]
    fn interrupt_reaps_the_leader_and_stops_a_term_ignoring_descendant() {
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' TERM; (printf 'ready\n'; while :; do sleep 1; done) & wait",
            ])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut ready = String::new();
            pipe.read_line(&mut ready).unwrap();
            if tx.send(ready).is_ok() {
                let mut rest = String::new();
                pipe.read_to_string(&mut rest).unwrap();
                let _ = tx.send(rest);
            }
        });
        let ready = rx.recv_timeout(Duration::from_secs(5));
        let interrupts = AtomicU64::new(2);
        assert_eq!(
            wait_for_stream(child, &interrupts, 1, &AtomicI32::new(0)).unwrap(),
            StreamExit::Interrupted
        );
        assert_eq!(ready.unwrap().trim(), "ready");
        // Both processes inherited this pipe; closure proves the descendant
        // didn't survive even if an OS init process still needs to reap it.
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "");
    }

    #[test]
    fn a_previous_interrupt_does_not_cancel_the_next_stream() {
        let child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        assert_eq!(
            wait_for_stream(child, &AtomicU64::new(1), 1, &AtomicI32::new(0)).unwrap(),
            StreamExit::Finished
        );
    }

    #[test]
    fn term_or_hangup_takes_precedence_over_a_pending_ctrl_c() {
        for signal in SHUTDOWN_SIGNALS {
            assert_eq!(
                stop_reason(&AtomicU64::new(2), 1, &AtomicI32::new(signal)),
                Some(StreamExit::Shutdown)
            );
        }
    }
}
