#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GH: &str = r#"#!/bin/sh
printf 'gh %s\n' "$*" >> "$CALLS"
if [ "$GH_HOST" != github.com ] || [ "${GH_DEBUG+x}${DEBUG+x}" ]; then
  printf '%s\n' 'gh fixture: unsafe host or debug inheritance' >&2
  exit 92
fi
case "$*" in
  'auth status --active --hostname github.com --json hosts')
    if [ "$(IFS= read -r state < "$AUTH_STATE"; printf '%s' "$state")" = logged-in ]; then
      printf '%s\n' '{"hosts":{"github.com":[{"active":true,"state":"success","login":"fixture-user","token":"FAKE_SECRET_DO_NOT_PRINT"}]}}'
    else
      printf '%s\n' '{"hosts":{}}'
    fi
    ;;
  'auth login --web --hostname github.com --skip-ssh-key')
    printf '%s\n' logged-in > "$AUTH_STATE"
    ;;
  'auth logout --hostname github.com')
    printf '%s\n' logged-out > "$AUTH_STATE"
    ;;
  'api user/repos?affiliation=owner,collaborator,organization_member&sort=pushed&per_page=100 --hostname github.com --paginate --slurp')
    printf '%s\n' '[[{"full_name":"fixture-org/pick-alpha"},{"full_name":"fixture-org/no-match"}],[{"full_name":"fixture-user/pick-beta"}]]'
    ;;
  'pr list '*)
    if [ -f "$HOME/prs.json" ]; then /bin/cat "$HOME/prs.json"; else printf '%s\n' '[]'; fi
    ;;
  'pr view 7 --repo fixture-user/menu --web') ;;
  'pr view 7 --repo fixture-user/menu --json '*) /bin/cat "$HOME/pr.json" ;;
  'pr diff 7 --repo fixture-user/menu')
    printf '%s\n' 'diff --git a/a b/a' '--- a/a' '+++ b/a' '@@ -1 +1 @@' '-x' '+y'
    ;;
  'pr comment 7 --repo fixture-user/menu --body-file '*) ;;
  *)
    printf '%s\n' 'gh fixture: unexpected arguments' >&2
    exit 91
    ;;
esac
"#;

const LAUNCHCTL: &str = r#"#!/bin/sh
printf 'launchctl %s\n' "$*" >> "$CALLS"
if [ "$LC_ALL" != C ] || [ -t 0 ]; then
  printf '%s\n' 'launchctl fixture: expected C locale and no terminal stdin' >&2
  exit 92
fi
case "$1" in
  print)
    if [ -f "$DAEMON_STATE" ]; then
      printf '%s\n' "state = running"
    else
      printf '%s\n' 'Could not find service "io.a2review.daemon" in domain for user gui: 501' >&2
      exit 113
    fi
    ;;
  bootstrap)
    : > "$DAEMON_STATE"
    ;;
  bootout)
    if [ ! -f "$DAEMON_STATE" ]; then
      printf '%s\n' 'Could not find service "io.a2review.daemon" in domain for user gui: 501' >&2
      exit 113
    fi
    /bin/rm "$DAEMON_STATE"
    ;;
  *)
    exit 91
    ;;
esac
"#;

const SYSTEMCTL: &str = r#"#!/bin/sh
printf 'systemctl %s\n' "$*" >> "$CALLS"
if [ "$LC_ALL" != C ] || [ -t 0 ]; then
  printf '%s\n' 'systemctl fixture: expected C locale and no terminal stdin' >&2
  exit 92
fi
case "$2" in
  show)
    if [ -f "$DAEMON_STATE" ]; then
      printf '%s\n' 'LoadState=loaded' 'ActiveState=active'
    else
      printf '%s\n' 'LoadState=not-found' 'ActiveState=inactive'
      exit 4
    fi
    ;;
  status)
    if [ -f "$DAEMON_STATE" ]; then
      printf '%s\n' 'Active: active (waiting)'
    else
      printf '%s\n' 'Unit a2review.timer could not be found.' >&2
      exit 4
    fi
    ;;
  daemon-reload) ;;
  enable)
    : > "$DAEMON_STATE"
    ;;
  disable|stop)
    if [ -f "$DAEMON_STATE" ]; then /bin/rm "$DAEMON_STATE"; fi
    ;;
  *)
    exit 91
    ;;
esac
"#;

const SHA: &str = "1234567890abcdef1234567890abcdef12345678";

struct Fixture {
    temp: PathBuf,
    _children: MutexGuard<'static, ()>,
}

impl Fixture {
    fn new() -> Self {
        // openpty does not set CLOEXEC atomically on Darwin. Do not fork a
        // fixture child while another test is setting up its terminal.
        static CHILDREN: Mutex<()> = Mutex::new(());
        let children = CHILDREN.lock().unwrap_or_else(|e| e.into_inner());
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let temp = std::env::temp_dir().join(format!(
            "a2review-cli-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&temp).unwrap();
        fs::create_dir(temp.join("bin")).unwrap();
        let f = Self {
            temp,
            _children: children,
        };
        f.stub("gh", GH);
        f.stub("id", "#!/bin/sh\n[ \"$1\" = -u ] && printf '501\\n'\n");
        f.stub("launchctl", LAUNCHCTL);
        f.stub("systemctl", SYSTEMCTL);
        fs::write(f.temp.join("auth"), "logged-in\n").unwrap();
        f
    }

    fn stub(&self, name: &str, script: &str) {
        let path = self.temp.join("bin").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn config(&self) -> PathBuf {
        self.temp.join("config.toml")
    }

    fn command(&self) -> Command {
        let mut cmd = self.command_for_default_path();
        cmd.arg("--config").arg(self.config());
        cmd
    }

    fn command_for_default_path(&self) -> Command {
        self.command_at(std::path::Path::new(env!("CARGO_BIN_EXE_a2review")))
    }

    fn command_at(&self, binary: &std::path::Path) -> Command {
        let mut cmd = Command::new(binary);
        cmd.current_dir(&self.temp)
            .env_clear()
            .env("HOME", &self.temp)
            .env("USERPROFILE", &self.temp)
            .env("GH_CONFIG_DIR", self.temp.join("gh-config"))
            .env("GH_HOST", "enterprise.invalid")
            .env("GH_DEBUG", "api")
            .env("DEBUG", "1")
            .env("XDG_CONFIG_HOME", self.temp.join("xdg-config"))
            .env("TMPDIR", &self.temp)
            .env("PATH", self.temp.join("bin"))
            .env("TERM", "xterm")
            .env("LC_ALL", "POSIX")
            .env("CALLS", self.temp.join("calls"))
            .env("AUTH_STATE", self.temp.join("auth"))
            .env("DAEMON_STATE", self.temp.join("daemon"));
        cmd
    }

    fn menu_config(&self) {
        fs::write(self.config(), "[[repos]]\nrepo = \"fixture-user/menu\"\n").unwrap();
    }

    /// PR 7 waits for a review by a fixture model, which runs while `hold` exists.
    fn waiting_pr(&self) {
        let pr = serde_json::json!({
            "number": 7, "title": "waiting-change", "isDraft": false,
            "isCrossRepository": false, "headRefOid": SHA, "baseRefOid": "b".repeat(40),
            "body": "Implemented-By: Claude Code",
        });
        fs::write(self.temp.join("pr.json"), pr.to_string()).unwrap();
        fs::write(self.temp.join("prs.json"), format!("[{pr}]")).unwrap();
        let home = self.temp.display();
        self.stub(
            "model",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo model-1.2; exit; fi\nprintf '%s\\n' $$ > '{home}/model-pid'\n\
                 while [ -e '{home}/hold' ]; do /bin/sleep 0.05; done\n\
                 printf '%s\\n' '{{\"verdict\":\"PASS\",\"findings\":[],\"checked_risks\":[\"fixture\"]}}'\n"
            ),
        );
        fs::write(
            self.config(),
            format!(
                "[[repos]]\nrepo = \"fixture-user/menu\"\n\n[[reviewers]]\nid = \"fixture-model\"\n\
                 adapter = \"custom\"\nfamily = \"gpt\"\nmodel = \"m1\"\nbin = \"{home}/bin/model\"\n\
                 args_template = [\"{{{{model}}}}\"]\nenabled = true\n"
            ),
        )
        .unwrap();
    }

    fn calls(&self, call: &str) -> usize {
        let calls = fs::read_to_string(self.temp.join("calls")).unwrap_or_default();
        calls.lines().filter(|line| line.contains(call)).count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp);
    }
}
fn local_flags(tty: &File) -> libc::tcflag_t {
    let mut term = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: descriptor refers to our PTY and tcgetattr fills the structure on success.
    assert_eq!(
        unsafe { libc::tcgetattr(tty.as_raw_fd(), term.as_mut_ptr()) },
        0
    );
    // SAFETY: tcgetattr succeeded.
    unsafe { term.assume_init().c_lflag & (libc::ICANON | libc::ECHO) }
}

struct Terminal {
    master: Option<File>,
    child: Child,
    buffer: Vec<u8>,
    cursor: usize,
    owned_group: Option<libc::pid_t>,
    original_flags: libc::tcflag_t,
}

impl Terminal {
    fn start(mut cmd: Command, width: u16, height: u16) -> Self {
        let mut master = -1;
        let mut slave = -1;
        let mut window = libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills two owned fds. Other outputs are optional.
        unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut window,
                ),
                0,
                "{}",
                io::Error::last_os_error()
            );
        }
        // SAFETY: each fd was just opened and is moved to exactly one owner.
        let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
            // SAFETY: fd is valid and applies only to the fixture PTY.
            assert_ne!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                -1
            );
        }
        // SAFETY: the new master is owned by the test and fcntl takes an integer here.
        assert_ne!(
            unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
            -1
        );
        let original_flags = local_flags(&slave);
        cmd.stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // SAFETY: only async-signal-safe syscalls are used in the child before exec.
        unsafe {
            cmd.pre_exec(|| {
                #[cfg(target_os = "macos")]
                let tty_ioctl = libc::c_ulong::from(libc::TIOCSCTTY);
                #[cfg(target_os = "linux")]
                let tty_ioctl = libc::TIOCSCTTY;
                if libc::setsid() == -1 || libc::ioctl(libc::STDIN_FILENO, tty_ioctl, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Self {
            master: Some(master),
            child: cmd.spawn().unwrap(),
            buffer: Vec::new(),
            cursor: 0,
            owned_group: None,
            original_flags,
        }
    }

    fn send(&mut self, keys: &[u8]) {
        self.master.as_mut().unwrap().write_all(keys).unwrap();
    }

    fn drain(&mut self) {
        let mut chunk = [0; 2048];
        match self.master.as_mut().unwrap().read(&mut chunk) {
            Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) || e.raw_os_error() == Some(libc::EIO) => {}
            Err(e) => panic!("terminal read failed: {e}"),
        }
    }

    fn wait_for(&mut self, prompt: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            self.drain();
            let remaining = &self.buffer[self.cursor..];
            let matched_end = if prompt.starts_with('\x1b') {
                remaining
                    .windows(prompt.len())
                    .position(|w| w == prompt.as_bytes())
                    .map(|start| start + prompt.len())
            } else {
                // Ratatui moves the cursor between visible characters (in particular
                // wide glyphs). Match text across CSI sequences while keeping the
                // original transcript cursor for later screen-switch assertions.
                let mut plain = Vec::new();
                let mut ends = Vec::new();
                let mut i = 0;
                while i < remaining.len() {
                    if remaining[i..].starts_with(b"\x1b[") {
                        let Some(end) = remaining[i + 2..]
                            .iter()
                            .position(|b| (0x40..=0x7e).contains(b))
                        else {
                            break;
                        };
                        i += 3 + end;
                    } else {
                        plain.push(remaining[i]);
                        i += 1;
                        ends.push(i);
                    }
                }
                plain
                    .windows(prompt.len())
                    .position(|w| w == prompt.as_bytes())
                    .map(|start| ends[start + prompt.len() - 1])
            };
            if let Some(matched_end) = matched_end {
                let text = String::from_utf8_lossy(&remaining[..matched_end]).into_owned();
                self.cursor += matched_end;
                return text;
            }
            assert!(
                self.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "did not see {prompt:?}:\n{}",
                String::from_utf8_lossy(&self.buffer)
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Wait for an effect outside the screen, reading like a real terminal.
    fn until(&mut self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            self.drain();
            assert!(
                Instant::now() < deadline,
                "{what}:\n{}",
                String::from_utf8_lossy(&self.buffer)
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Answer the review question with yes and wait for the fixture model.
    fn start_held_review(&mut self, f: &Fixture) -> libc::pid_t {
        fs::write(f.temp.join("hold"), "").unwrap();
        self.send(b"\r");
        self.wait_for("fixture-model");
        self.send(b"\r");
        let path = f.temp.join("model-pid");
        self.until("model did not start", || {
            fs::read_to_string(&path).is_ok_and(|pid| pid.ends_with('\n'))
        });
        self.observe_owned_group(&path)
    }

    fn until_gone(&mut self, pid: libc::pid_t) {
        // SAFETY: only checks existence of the owned fixture process.
        self.until("model still running", || unsafe { libc::kill(pid, 0) } != 0);
        self.owned_group = None;
    }

    fn pid(&self) -> libc::pid_t {
        self.child.id().try_into().unwrap()
    }

    fn observe_owned_group(&mut self, path: &std::path::Path) -> libc::pid_t {
        let pid = fs::read_to_string(path).unwrap().trim().parse().unwrap();
        assert!(pid > 0 && pid != self.pid());
        // SAFETY: only queries the process reported by the owned fixture.
        assert_eq!(unsafe { libc::getsid(pid) }, self.pid());
        // SAFETY: its independently launched process group must match its PID.
        assert_eq!(unsafe { libc::getpgid(pid) }, pid);
        self.owned_group = Some(pid);
        pid
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: sends a signal to the exact positive PID spawned by this test.
        assert_eq!(unsafe { libc::kill(self.pid(), signal) }, 0);
    }

    fn wait_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            // macOS can hold the PTY session leader in exit until its output is drained.
            self.drain();
            if let Some(status) = self.child.try_wait().unwrap() {
                self.drain();
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "terminal did not exit:\n{}",
                String::from_utf8_lossy(&self.buffer)
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(pid) = self.owned_group {
            // SAFETY: clean up on test failure only if the group is still in the
            // isolated session created for this fixture, never the test's session.
            unsafe {
                if libc::getsid(pid) == self.pid() && libc::getpgid(pid) == pid {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
        }
        drop(self.master.take()); // unblocks a Darwin PTY exit even on assertion failures
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn dashboard_restores_terminal_and_reopens_after_verified_binary_replacement() {
    let f = Fixture::new();
    f.menu_config();
    let binary = f.temp.join("bin/a2review");
    let replacement = f.temp.join("bin/a2review-next");
    fs::copy(env!("CARGO_BIN_EXE_a2review"), &binary).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_a2review"), &replacement).unwrap();
    let mut cmd = f.command_at(&binary);
    cmd.arg("--config").arg(f.config()).env("NO_COLOR", "1");
    let mut terminal = Terminal::start(cmd, 76, 26);
    terminal.wait_for("\x1b[?1049h");
    // Fixture stands in for the already verified and activated release.
    fs::rename(replacement, binary).unwrap();
    terminal.wait_for("\x1b[?1049l");
    terminal.wait_for("\x1b[?1049h");
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
    assert!(
        !f.temp.join("daemon").exists(),
        "update must not enable a daemon"
    );
}

#[test]
fn a_waiting_pr_is_previewed_and_reviewed_only_after_the_question() {
    let f = Fixture::new();
    f.waiting_pr();
    let mut terminal = Terminal::start(f.command(), 80, 24);
    terminal.wait_for("menu#7");
    // The settings show whether the reviewer can run.
    terminal.send(b",");
    terminal.wait_for("준비됨");
    // Below three actions and one repository: switch it off and on again.
    terminal.send(b"jjjj\r");
    let reviewer_on = || {
        a2review_core::config::Config::load(&f.config())
            .unwrap()
            .reviewers[0]
            .enabled
    };
    terminal.until("reviewer stayed on", || !reviewer_on());
    terminal.send(b"\r");
    terminal.until("reviewer stayed off", reviewer_on);
    terminal.send(b",");
    terminal.wait_for("menu#7");
    // Cancel: nothing runs.
    terminal.send(b"\r");
    terminal.wait_for("fixture-model");
    terminal.send(b"\x1b");
    thread::sleep(Duration::from_millis(200));
    assert!(!f.temp.join("model-pid").exists());
    // Preview: no model, no comment.
    terminal.send(b"\r");
    terminal.wait_for("fixture-model");
    terminal.send(b"p");
    terminal.wait_for("미리보기가");
    assert!(!f.temp.join("model-pid").exists());
    assert_eq!(f.calls("gh pr comment 7"), 0);
    // Enter twice reviews the PR and posts one comment.
    terminal.send(b"\r");
    terminal.wait_for("fixture-model");
    terminal.send(b"\r");
    terminal.until("comment was not posted", || f.calls("gh pr comment 7") == 1);
    terminal.wait_for("상세에서");
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
    assert_eq!(f.calls("gh pr comment 7"), 1);
}

#[test]
fn a_review_blocked_by_another_process_is_reported_as_not_run() {
    let f = Fixture::new();
    f.waiting_pr();
    let state_dir = f.temp.join(".cache/a2review");
    fs::create_dir_all(&state_dir).unwrap();
    let lock = File::create(state_dir.join("a2review.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut terminal = Terminal::start(f.command(), 100, 30);
    terminal.wait_for("menu#7");
    terminal.send(b"\r");
    terminal.wait_for("fixture-model");
    terminal.send(b"\r");
    // In the output first, then as the result once the job has ended.
    terminal.wait_for("시작하지");
    terminal.wait_for("시작하지");
    assert!(!f.temp.join("model-pid").exists());
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
}

#[test]
fn stopping_a_review_asks_first_stops_the_model_and_allows_a_retry() {
    let f = Fixture::new();
    f.waiting_pr();
    let mut terminal = Terminal::start(f.command(), 100, 30);
    terminal.wait_for("menu#7");
    let model = terminal.start_held_review(&f);
    for key in [b"q", b"x"] {
        terminal.send(key);
        terminal.wait_for("한도는");
        terminal.send(b"\x1b");
        thread::sleep(Duration::from_millis(100));
    }
    // SAFETY: only checks existence of the owned fixture process.
    assert_eq!(unsafe { libc::kill(model, 0) }, 0);
    terminal.send(b"x");
    terminal.wait_for("한도는");
    terminal.send(b"\r");
    terminal.until_gone(model);
    terminal.wait_for("중단됨");
    // The interrupted commit can be reviewed again.
    fs::remove_file(f.temp.join("hold")).unwrap();
    terminal.send(b"\r");
    terminal.wait_for("fixture-model");
    terminal.send(b"\r");
    terminal.until("retry did not finish", || f.calls("gh pr comment 7") == 1);
    terminal.wait_for("상세에서");
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
}

#[test]
fn termination_during_a_review_stops_the_model_and_restores_the_terminal() {
    let f = Fixture::new();
    f.waiting_pr();
    let mut terminal = Terminal::start(f.command(), 100, 30);
    terminal.wait_for("menu#7");
    let model = terminal.start_held_review(&f);
    terminal.signal(libc::SIGTERM);
    let _ = terminal.wait_exit();
    terminal.until_gone(model);
    let transcript = String::from_utf8_lossy(&terminal.buffer);
    assert!(transcript.contains("\x1b[?1049l"), "{transcript}");
}

#[test]
fn closing_the_terminal_ends_the_dashboard_and_its_review() {
    let f = Fixture::new();
    f.waiting_pr();
    let mut terminal = Terminal::start(f.command(), 100, 30);
    terminal.wait_for("menu#7");
    let model = terminal.start_held_review(&f);
    drop(terminal.master.take());
    let deadline = Instant::now() + Duration::from_secs(10);
    // SAFETY: only checks existence of the owned fixture process.
    while terminal.child.try_wait().unwrap().is_none() || unsafe { libc::kill(model, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "still running without a terminal"
        );
        thread::sleep(Duration::from_millis(10));
    }
    terminal.owned_group = None;
}

#[test]
fn updates_do_not_interrupt_a_running_review() {
    let f = Fixture::new();
    f.waiting_pr();
    let binary = f.temp.join("bin/a2review");
    let replacement = f.temp.join("bin/a2review-next");
    fs::copy(env!("CARGO_BIN_EXE_a2review"), &binary).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_a2review"), &replacement).unwrap();
    let mut command = f.command_at(&binary);
    command.arg("--config").arg(f.config());
    let mut terminal = Terminal::start(command, 120, 30);
    terminal.wait_for("menu#7");
    let model = terminal.start_held_review(&f);

    // The update runner reads this invalid config before accessing releases.
    // The request exercises the real command with no network or installation.
    let config = fs::read(f.config()).unwrap();
    fs::write(f.config(), "[invalid\n").unwrap();
    terminal.send(b",jj\r");
    terminal.wait_for("parse");
    terminal.wait_for("실패:");
    fs::write(f.config(), config).unwrap();

    // Fixture stands in for an activated release: reopen only after the review.
    fs::rename(replacement, binary).unwrap();
    let reopened = Instant::now() + Duration::from_millis(600);
    terminal.until("waiting", || Instant::now() >= reopened);
    // SAFETY: only checks existence of the owned fixture process.
    assert_eq!(unsafe { libc::kill(model, 0) }, 0);
    assert!(!String::from_utf8_lossy(&terminal.buffer).contains("\x1b[?1049l"));
    fs::remove_file(f.temp.join("hold")).unwrap();
    terminal.wait_for("\x1b[?1049l");
    terminal.wait_for("\x1b[?1049h");
    terminal.owned_group = None;
    assert_eq!(f.calls("gh pr comment 7"), 1);
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
}

#[test]
fn automatic_review_is_switched_only_after_the_question() {
    let f = Fixture::new();
    f.menu_config();
    let daemon = f.temp.join("daemon");
    let mut terminal = Terminal::start(f.command(), 110, 30);
    terminal.wait_for("fixture-user");
    terminal.send(b"a");
    terminal.wait_for("닫아도");
    terminal.send(b"\x1b");
    thread::sleep(Duration::from_millis(300));
    assert!(!daemon.exists());
    terminal.send(b"a");
    terminal.wait_for("닫아도");
    terminal.send(b"\r");
    terminal.send(b"q");
    terminal.until("daemon was not installed", || daemon.exists());
    terminal.wait_for("●");
    terminal.send(b"a");
    terminal.wait_for("커밋을");
    terminal.send(b"\r");
    terminal.until("daemon was not removed", || !daemon.exists());
    terminal.wait_for("껐습니다");
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
}

#[test]
fn board_shows_open_prs_with_reasons_and_restores_terminal_on_quit() {
    let f = Fixture::new();
    f.menu_config();
    let sha = SHA;
    let pr = |number: u64, title: &str, draft: bool| {
        serde_json::json!({
            "number": number, "title": title, "isDraft": draft, "isCrossRepository": false,
            "headRefOid": sha, "body": "Implemented-By: Claude Code",
        })
    };
    let prs = serde_json::json!([pr(7, "broken-review", false), pr(8, "unfinished", true)]);
    fs::write(f.temp.join("prs.json"), prs.to_string()).unwrap();
    let state_dir = f.temp.join(".cache/a2review");
    fs::create_dir_all(&state_dir).unwrap();
    let state = serde_json::json!({
        "schema_version": 1,
        "records": {format!("fixture-user/menu#7@{sha}::v1"): {
            "schema_version": 1, "repo": "fixture-user/menu", "pr_number": 7,
            "head_sha": sha, "policy_version": "v1", "impl_families": [], "impl_label": "",
            "reviewer_id": "synthetic-reviewer", "reviewer_family": null, "reviewer_model": "m",
            "status": "failed", "verdict": null, "message": "adapter-exited-2",
            "updated_at": "2026-01-01T00:00:00Z"
        }}
    });
    fs::write(state_dir.join("state.json"), state.to_string()).unwrap();
    let mut cmd = f.command();
    cmd.env("NO_COLOR", "1");
    let mut terminal = Terminal::start(cmd, 80, 24);
    terminal.wait_for("\x1b[?1049h");
    // The reason is on the first screen, before any key.
    terminal.wait_for("menu#7");
    terminal.wait_for("adapter-exited-2");
    terminal.cursor = 0;
    terminal.wait_for("menu#8");
    terminal.send(b"o");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(f.temp.join("calls"))
        .unwrap()
        .contains("gh pr view 7 --repo fixture-user/menu --web")
    {
        terminal.drain();
        assert!(Instant::now() < deadline, "PR was not opened");
        thread::sleep(Duration::from_millis(10));
    }
    terminal.send(b"m");
    terminal.wait_for("\x1b[?1000l");
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
    let transcript = String::from_utf8_lossy(&terminal.buffer);
    assert!(transcript.contains("\x1b[?1049l"), "{transcript}");
    assert!(!transcript.contains("\x1b[1m"), "{transcript}");
}

#[test]
fn plain_ci_and_json_keep_non_dashboard_output() {
    let f = Fixture::new();
    f.menu_config();
    for (flag, ci) in [(true, false), (false, true)] {
        let mut command = f.command();
        if flag {
            command.arg("--plain");
        }
        if ci {
            command.env("CI", "true");
        }
        let mut terminal = Terminal::start(command, 100, 30);
        assert!(terminal.wait_exit().success());
        assert!(String::from_utf8_lossy(&terminal.buffer).contains("a2review daemon install"));
        assert!(
            !terminal
                .buffer
                .windows(b"\x1b[?1049h".len())
                .any(|w| w == b"\x1b[?1049h")
        );
    }
    for args in [&["status", "--json"][..], &["--json"][..]] {
        let output = f.command().args(args).output().unwrap();
        assert!(output.status.success());
        let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(parsed.get("records").is_some());
    }
    let mut command = f.command();
    command.arg("--json");
    let mut terminal = Terminal::start(command, 100, 30);
    assert!(terminal.wait_exit().success());
    assert!(serde_json::from_slice::<serde_json::Value>(&terminal.buffer).is_ok());
}

#[test]
fn repo_toggle_and_manage_suspend_and_resume() {
    let f = Fixture::new();
    f.menu_config();
    let mut terminal = Terminal::start(f.command(), 110, 30);
    terminal.wait_for("열린");
    terminal.send(b",jjj\r");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(f.config())
        .unwrap()
        .contains("enabled = false")
    {
        terminal.drain();
        assert!(Instant::now() < deadline, "repo toggle did not persist");
        thread::sleep(Duration::from_millis(10));
    }

    // SGR left click on "저장소 관리": below the header, border and title.
    terminal.send(b"\x1b[<0;6;4M\r");
    terminal.wait_for("\x1b[?1049l");
    terminal.wait_for("연결된 저장소 관리");
    terminal.send(b"\x1b");
    terminal.wait_for("\x1b[?1049h");
    // Back on the screen the dialog was opened from.
    terminal.wait_for("저장소");

    // Ctrl+C in a dialog cancels it: no change and no error.
    let config = fs::read_to_string(f.config()).unwrap();
    terminal.send(b"\r");
    terminal.wait_for("연결된 저장소 관리");
    terminal.send(b"\x03");
    terminal.wait_for("\x1b[?1049h");
    let screen = terminal.wait_for("종료");
    assert!(!screen.contains("완료되지 않았습니다"), "{screen}");
    assert_eq!(fs::read_to_string(f.config()).unwrap(), config);
    terminal.send(b"q");
    assert!(terminal.wait_exit().success());
}

#[test]
fn term_while_suspended_keeps_the_main_screen() {
    let f = Fixture::new();
    f.menu_config();
    let mut terminal = Terminal::start(f.command(), 110, 30);
    terminal.wait_for("열린");
    terminal.send(b",j\r");
    terminal.wait_for("\x1b[?1049l");
    terminal.wait_for("gh 로그아웃을 진행할까요?");
    assert_eq!(
        local_flags(terminal.master.as_ref().unwrap()),
        terminal.original_flags
    );
    terminal.signal(libc::SIGTERM);
    let _ = terminal.wait_exit();
    assert_eq!(
        local_flags(terminal.master.as_ref().unwrap()),
        terminal.original_flags
    );
    let rest = &terminal.buffer[terminal.cursor..];
    assert!(
        !rest
            .windows(b"\x1b[?1049h".len())
            .any(|w| w == b"\x1b[?1049h")
    );
}

#[test]
fn an_unresponsive_account_probe_does_not_trap_the_terminal() {
    let f = Fixture::new();
    f.menu_config();
    f.stub("gh", "#!/bin/sh\ntrap 'printf stopped > \"$AUTH_STATE\"; exit 0' TERM\nprintf running > \"$AUTH_STATE\"\nwhile :; do /bin/sleep 1; done\n");
    let mut term = Terminal::start(f.command(), 110, 30);
    term.wait_for("열린");
    let started = Instant::now();
    while fs::read_to_string(f.temp.join("auth")).as_deref().ok() != Some("running") {
        assert!(started.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    term.send(b"q");
    assert!(term.wait_exit().success());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(fs::read_to_string(f.temp.join("auth")).unwrap(), "stopped");
    assert_eq!(
        local_flags(term.master.as_ref().unwrap()),
        term.original_flags
    );
}

#[test]
fn first_run_can_decline_onboarding_and_return_without_writing_a_config() {
    let f = Fixture::new();
    fs::write(f.temp.join("auth"), "logged-out\n").unwrap();
    let mut term = Terminal::start(f.command(), 110, 30);
    term.wait_for("\x1b[?1049h");
    term.wait_for("\x1b[?1049l");
    term.wait_for("브라우저에서 GitHub에 로그인할까요?");
    term.send(b"n\r");
    term.wait_for("\x1b[?1049h");
    term.wait_for("열린");
    term.send(b"q");
    assert!(term.wait_exit().success());
    assert!(!f.config().exists());
    assert!(
        !fs::read_to_string(f.temp.join("calls"))
            .unwrap()
            .contains("gh auth login")
    );
}
