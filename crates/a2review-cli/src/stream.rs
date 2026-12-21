use std::path::Path;

#[cfg(unix)]
use std::{
    io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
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
            ctrlc::set_handler(move || {
                handler_counter.fetch_add(1, Ordering::Relaxed);
            })
            .map_err(|e| format!("could not register Ctrl+C handler: {e}"))?;
            Ok(Self { interrupts })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    #[cfg(unix)]
    pub fn watch(&self, config: &Path, interval: u64) -> Result<(), String> {
        self.run_watch(config, &["--interval", &interval.to_string()])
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
        let generation = self.interrupts.load(Ordering::Relaxed);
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
            .arg("watch")
            .args(args)
            .env("TMPDIR", temp.path());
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
    pub fn watch(&self, path: &Path, interval: u64) -> Result<(), String> {
        let cfg = a2review_core::config::Config::load(path).map_err(|e| e.to_string())?;
        crate::run_watch_loop(&cfg, false, interval, None, false, false).map(|_| ())
    }

    #[cfg(not(unix))]
    pub fn watch_once(&self, path: &Path, dry_run: bool) -> Result<(), String> {
        let cfg = a2review_core::config::Config::load(path).map_err(|e| e.to_string())?;
        crate::run_watch_loop(&cfg, true, cfg.poll_interval_secs, None, dry_run, false).map(|_| ())
    }

    pub fn daemon_logs(&self) -> Result<(), String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let generation = self.interrupts.load(Ordering::Relaxed);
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
        if self.interrupts.load(Ordering::Relaxed) != generation {
            println!("{on_interrupt}");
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
        match wait_for_stream(child, &self.interrupts, generation)
            .map_err(|e| format!("{description}: {e}"))?
        {
            StreamExit::Finished => Ok(()),
            StreamExit::Interrupted => {
                println!("{on_interrupt}");
                Ok(())
            }
        }
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum StreamExit {
    Finished,
    Interrupted,
}

#[cfg(unix)]
fn wait_for_stream(
    mut child: Child,
    interrupts: &AtomicU64,
    generation: u64,
) -> io::Result<StreamExit> {
    loop {
        if interrupts.load(Ordering::Relaxed) != generation {
            stop_group(&mut child)?;
            return Ok(StreamExit::Interrupted);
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
fn stop_group(child: &mut Child) -> io::Result<()> {
    let pgid = i32::try_from(child.id()).map_err(io::Error::other)?;
    let terminated = signal_group(pgid, libc::SIGTERM);
    if terminated.is_ok() {
        thread::sleep(Duration::from_millis(200));
    }
    // Reap the direct child only after the last group signal. Its PID is the
    // PGID and must remain reserved until then, even if the leader exits first.
    signal_group(pgid, libc::SIGKILL)?;
    child.wait()?;
    Ok(())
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
            wait_for_stream(child, &interrupts, 1).unwrap(),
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
            wait_for_stream(child, &AtomicU64::new(1), 1).unwrap(),
            StreamExit::Finished
        );
    }
}
