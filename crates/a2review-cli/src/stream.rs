use std::path::Path;

#[cfg(unix)]
use std::{
    io, mem,
    os::unix::fs::PermissionsExt,
    process::{Child, Command},
    ptr,
    sync::atomic::{AtomicI32, Ordering},
    thread,
    time::Duration,
};

mod capture;
pub(crate) use capture::{Capture, sanitize_line};

#[cfg(unix)]
/// This program with a private temporary directory.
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
static SHUTDOWN_SIGNAL: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn note_shutdown(signal: libc::c_int) {
    // Lock-free, no I/O or allocation. Preserve the first termination reason.
    let _ = SHUTDOWN_SIGNAL.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
}

#[cfg(unix)]
pub(crate) struct ShutdownSignals {
    previous: [Option<(libc::c_int, libc::sigaction)>; 3],
}

#[cfg(unix)]
impl ShutdownSignals {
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
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::sync::mpsc;

    #[test]
    fn stopping_reaps_the_leader_and_stops_a_term_ignoring_descendant() {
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
        stop_group(&mut child).unwrap();
        assert_eq!(ready.unwrap().trim(), "ready");
        // Both processes inherited this pipe; closure proves the descendant
        // didn't survive even if an OS init process still needs to reap it.
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "");
    }
}
