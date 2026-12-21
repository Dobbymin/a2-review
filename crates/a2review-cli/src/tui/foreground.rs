use std::{
    io,
    process::{Command, ExitStatus},
};
#[cfg(unix)]
use std::{mem, os::unix::process::CommandExt, process::Child, ptr, thread, time::Duration};

#[cfg(not(unix))]
pub(super) fn run(mut command: Command) -> io::Result<ExitStatus> {
    command.status()
}

#[cfg(unix)]
pub(super) fn run(mut command: Command) -> io::Result<ExitStatus> {
    let mut terminal = Tty::capture()?;
    command.process_group(0);
    if terminal.group.is_some() {
        // SAFETY: no locks or allocation are used by the success path of this
        // post-fork hook. setpgid runs before pre_exec; give the child the tty
        // before it can execute a command that might otherwise get SIGTTIN.
        unsafe {
            command.pre_exec(|| {
                // Once the tty is handed over, an immediate Ctrl+C should
                // terminate the helper, not set a copied parent-only flag.
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                        return Err(io::Error::last_os_error());
                    }
                }
                without_sigttou(|| check(libc::tcsetpgrp(libc::STDIN_FILENO, libc::getpgrp())))
            });
        }
    }
    let outcome = (|| {
        if crate::stream::shutdown_requested() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let mut child = ActiveChild(Some(command.spawn()?));
        loop {
            if crate::stream::shutdown_requested() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let running = child.0.as_mut().expect("foreground child");
            if let Some(status) = completed(running)? {
                child.0.take();
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(25));
        }
    })();
    // Always take the tty back, even if spawn failed after pre_exec or the
    // helper was killed while dialoguer owned raw mode.
    let restored = terminal.restore();
    outcome.and_then(|status| restored.map(|()| status))
}

#[cfg(unix)]
struct ActiveChild(Option<Child>);

#[cfg(unix)]
impl Drop for ActiveChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = crate::stream::stop_group(child);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn completed(child: &mut Child) -> io::Result<Option<ExitStatus>> {
    // Observe stopped/exited children without reaping their reserved PGID.
    // In particular Ctrl+Z must not strand the dashboard in a background group.
    let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
    // SAFETY: waitid fills the initialized siginfo storage on a state change.
    let mut info = unsafe { mem::zeroed::<libc::siginfo_t>() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WSTOPPED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted {
            Ok(None)
        } else {
            Err(error)
        };
    }
    if info.si_signo == 0 {
        return Ok(None);
    }
    // A stopped/trapped helper cannot act on SIGTERM until resumed. Kill the
    // group before reaping its reserved leader, just as when it has exited.
    crate::stream::finish_group(child).map(Some)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn completed(child: &mut Child) -> io::Result<Option<ExitStatus>> {
    child.try_wait()
}

#[cfg(unix)]
struct Tty {
    group: Option<libc::pid_t>,
    mode: libc::termios,
    restored: bool,
}

#[cfg(unix)]
impl Tty {
    fn capture() -> io::Result<Self> {
        // SAFETY: both operations refer to the inherited TTY; tcgetattr writes
        // into initialized storage.
        let mut mode = unsafe { mem::zeroed::<libc::termios>() };
        check(unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut mode) })?;
        let pgrp = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) };
        let group = if pgrp < 0 {
            let error = io::Error::last_os_error();
            // Some PTYs have no controlling session. They still support
            // termios, but have no foreground group to hand over.
            if error.raw_os_error() != Some(libc::ENOTTY) {
                return Err(error);
            }
            None
        } else if pgrp != unsafe { libc::getpgrp() } {
            return Err(io::Error::other(
                "dashboard is not the terminal foreground job",
            ));
        } else {
            Some(pgrp)
        };
        Ok(Self {
            group,
            mode,
            restored: false,
        })
    }

    fn restore(&mut self) -> io::Result<()> {
        self.restored = true;
        without_sigttou(|| {
            // SAFETY: use the original tty descriptor, its previous foreground
            // group, and the mode captured before invoking the helper.
            let group = self.group.map_or(Ok(()), |pgrp| {
                check(unsafe { libc::tcsetpgrp(libc::STDIN_FILENO, pgrp) })
            });
            let mode =
                check(unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.mode) });
            group.and(mode)
        })
    }
}

#[cfg(unix)]
impl Drop for Tty {
    fn drop(&mut self) {
        if !self.restored {
            let _ = self.restore();
        }
    }
}

#[cfg(unix)]
fn without_sigttou(action: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // SAFETY: valid signal sets on the stack; SIGTTOU is blocked only on this
    // thread and the prior mask is restored before returning or exec.
    unsafe {
        let mut set = mem::zeroed();
        let mut old = mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTTOU);
        let code = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old);
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        let outcome = action();
        let code = libc::pthread_sigmask(libc::SIG_SETMASK, &old, ptr::null_mut());
        outcome.and(if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code))
        })
    }
}

#[cfg(unix)]
fn check(code: libc::c_int) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::{os::unix::process::ExitStatusExt, time::Instant};

    #[test]
    fn a_stopped_helper_is_killed_and_reaped() {
        let child = Command::new("/bin/sh")
            .args(["-c", "kill -STOP $$"])
            .process_group(0)
            .spawn()
            .unwrap();
        let mut child = ActiveChild(Some(child));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = completed(child.0.as_mut().unwrap()).unwrap() {
                child.0.take();
                assert_eq!(status.signal(), Some(libc::SIGKILL));
                break;
            }
            assert!(Instant::now() < deadline, "stopped helper was not reaped");
            thread::sleep(Duration::from_millis(10));
        }
    }
}
