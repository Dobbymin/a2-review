#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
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
    printf '%s\n' "$PPID" > "$WATCH_PID"
    printf '%s\n' '[]'
    ;;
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

const LOG_STREAM: &str = r#"#!/bin/sh
printf '%s %s\n' "$0" "$*" >> "$CALLS"
printf '%s\n' "$$" > "$STREAM_PID"
printf 'fixture daemon stream is open\n'
# Bound this fixture even if a regression leaves the log process running.
exec /bin/sleep 20
"#;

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
        f.stub("tail", LOG_STREAM);
        f.stub("journalctl", LOG_STREAM);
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_a2review"));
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
            .env("DAEMON_STATE", self.temp.join("daemon"))
            .env("STREAM_PID", self.temp.join("stream-pid"))
            .env("WATCH_PID", self.temp.join("watch-pid"));
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        must_succeed(self.run(args))
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.temp.join("calls")).unwrap_or_default()
    }

    fn menu(&self, input: &[u8]) -> String {
        let mut child = self
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "menu did not exit:\nstdout: {}\nstderr: {}\ncalls: {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                    self.calls(),
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
        must_succeed(child.wait_with_output().unwrap())
    }

    fn menu_config(&self) {
        fs::write(self.config(), "[[repos]]\nrepo = \"fixture-user/menu\"\n").unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp);
    }
}

fn must_succeed(output: Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "status: {}\nstdout: {stdout}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.into_owned()
}

#[test]
fn auth_commands_delegate_to_mock_gh() {
    let f = Fixture::new();
    let status = f.ok(&["auth", "status"]);
    assert!(status.contains("fixture-user"), "{status}");
    assert!(!status.contains("FAKE_SECRET_DO_NOT_PRINT"), "{status}");
    f.ok(&["auth", "logout"]);
    let status = f.run(&["auth", "status"]);
    assert!(!String::from_utf8_lossy(&status.stdout).contains("@fixture-user"));
    f.ok(&["auth", "login"]);
    assert!(f.ok(&["auth", "status"]).contains("@fixture-user"));
    assert!(
        !f.config().exists(),
        "auth should not write a2review config"
    );
    assert_eq!(
        f.calls().lines().collect::<Vec<_>>(),
        [
            "gh auth status --active --hostname github.com --json hosts",
            "gh auth logout --hostname github.com",
            "gh auth status --active --hostname github.com --json hosts",
            "gh auth login --web --hostname github.com --skip-ssh-key",
            "gh auth status --active --hostname github.com --json hosts",
        ],
    );
}

#[test]
fn repo_commands_preserve_config_and_support_no_auth_manual_add() {
    let f = Fixture::new();
    f.ok(&["repo", "add", "fixture-org/default"]);
    let cfg = a2review_core::config::Config::load(&f.config()).unwrap();
    assert_eq!(cfg.repos.len(), 1);
    assert_eq!(
        cfg.repos[0].context_mode,
        a2review_core::model::ContextMode::DiffOnly
    );
    assert!(f.calls().is_empty(), "manual add should not call gh");

    let original = concat!(
        "# top-level stays\n",
        "gh_bin = 'gh' # settings stay\n",
        "\n",
        "[[repos]]\n",
        "repo = 'fixture-org/keep'\n",
        "enabled   =   true # switch comment stays\n",
        "\n",
        "[future_section]\n",
        "extra = [ 1,  2 ] # future settings stay\n",
    );
    fs::write(f.config(), original).unwrap();
    fs::remove_file(f.temp.join("bin").join("gh")).unwrap();
    f.ok(&["repo", "disable", "fixture-org/keep"]);
    let changed = fs::read_to_string(f.config()).unwrap();
    assert!(
        changed.contains("enabled   =   false # switch comment stays"),
        "{changed}"
    );
    f.ok(&["repo", "enable", "fixture-org/keep"]);

    let checkout = f.temp.join("local checkout");
    fs::create_dir(&checkout).unwrap();
    f.ok(&[
        "repo",
        "add",
        "fixture-org/inspect",
        "--context-mode",
        "worktree-readonly",
        "--local-path",
        checkout.to_str().unwrap(),
    ]);
    let listed = f.ok(&["repo", "list"]);
    assert!(listed.contains("fixture-org/keep"), "{listed}");
    assert!(listed.contains("fixture-org/inspect"), "{listed}");
    let cfg = a2review_core::config::Config::load(&f.config()).unwrap();
    assert_eq!(cfg.repos.len(), 2);
    assert_eq!(cfg.repos[1].local_path.as_deref(), Some(checkout.as_path()));
    assert_eq!(
        cfg.repos[1].context_mode,
        a2review_core::model::ContextMode::WorktreeReadonly
    );
    let before_invalid = fs::read_to_string(f.config()).unwrap();
    assert!(!f.run(&["repo", "add", "../.."]).status.success());
    assert_eq!(fs::read_to_string(f.config()).unwrap(), before_invalid);
    f.ok(&["repo", "remove", "fixture-org/inspect"]);
    assert!(!f.ok(&["repo", "list"]).contains("fixture-org/inspect"));
    let saved = fs::read_to_string(f.config()).unwrap();
    for line in original.lines().filter(|line| !line.is_empty()) {
        assert!(
            saved.lines().any(|actual| actual == line),
            "lost {line:?}:\n{saved}"
        );
    }
}

#[test]
fn inactive_daemon_stop_and_dry_run_return_to_refreshed_menu() {
    let f = Fixture::new();
    f.menu_config();
    let stdout = f.menu(b"5\n4\nq\n");
    assert_eq!(stdout.matches("선택: ").count(), 3, "{stdout}");
    assert_eq!(
        stdout.matches("GitHub: @fixture-user").count(),
        3,
        "{stdout}"
    );
    let calls = f.calls();
    assert!(
        calls.contains("gh pr list --repo fixture-user/menu"),
        "{calls}"
    );
    assert_eq!(calls.matches("gh auth status").count(), 3, "{calls}");
    assert!(!calls.contains("launchctl bootout"), "{calls}");
    assert!(!calls.contains(" disable "), "{calls}");
}

#[test]
fn missing_gh_shows_install_guidance_without_onboarding() {
    let f = Fixture::new();
    fs::remove_file(f.temp.join("bin").join("gh")).unwrap();
    let stdout = f.menu(b"q\n");
    assert!(stdout.contains("https://cli.github.com/"), "{stdout}");
    assert!(
        !stdout.contains("브라우저에서 GitHub에 로그인할까요?"),
        "{stdout}"
    );
    assert!(!f.config().exists());
}

#[test]
fn declining_login_skips_onboarding_and_does_not_repeat_prompt() {
    let f = Fixture::new();
    fs::write(f.temp.join("auth"), "logged-out\n").unwrap();
    let stdout = f.menu(b"n\n5\nq\n");
    assert_eq!(
        stdout
            .matches("브라우저에서 GitHub에 로그인할까요?")
            .count(),
        1,
        "{stdout}"
    );
    assert_eq!(stdout.matches("선택: ").count(), 2, "{stdout}");
    assert!(!f.config().exists());
    assert!(!f.calls().contains("gh auth login"), "{}", f.calls());
    assert!(!f.calls().contains("gh api "), "{}", f.calls());
}

struct Terminal {
    master: Option<File>,
    child: Child,
    buffer: Vec<u8>,
    cursor: usize,
    owned_group: Option<libc::pid_t>,
}

impl Terminal {
    fn start(mut cmd: Command) -> Self {
        // These scenarios exercise the original line-oriented interactive menu.
        cmd.arg("--plain");
        let mut master = -1;
        let mut slave = -1;
        let mut window = libc::winsize {
            ws_row: 35,
            ws_col: 120,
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
        }
    }

    fn send(&mut self, keys: &[u8]) {
        self.master.as_mut().unwrap().write_all(keys).unwrap();
    }

    fn wait_for_raw_input(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let fd = self.master.as_ref().unwrap().as_raw_fd();
        loop {
            let mut attrs = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: fd is the fixture PTY; tcgetattr initializes attrs on success.
            assert_eq!(unsafe { libc::tcgetattr(fd, attrs.as_mut_ptr()) }, 0);
            let flags = unsafe { attrs.assume_init() }.c_lflag;
            if flags & (libc::ICANON | libc::ISIG) == 0 {
                return;
            }
            assert!(
                self.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "terminal did not enter raw input mode"
            );
            thread::sleep(Duration::from_millis(10));
        }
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
            if let Some(n) = remaining
                .windows(prompt.len())
                .position(|w| w == prompt.as_bytes())
            {
                let matched_end = n + prompt.len();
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

    fn pid(&self) -> libc::pid_t {
        self.child.id().try_into().unwrap()
    }

    fn observe_owned_group(&mut self, path: &std::path::Path) -> libc::pid_t {
        let deadline = Instant::now() + Duration::from_secs(2);
        let raw = loop {
            match fs::read_to_string(path) {
                Ok(text) if !text.trim().is_empty() => break text,
                _ if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("timed out waiting for {}: {e}", path.display()),
                Ok(_) => panic!("timed out waiting for non-empty {}", path.display()),
            }
        };
        let pid = raw.trim().parse().unwrap();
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

    fn quit(mut self) {
        self.send(b"q\n");
        let status = self.wait_exit();
        assert!(status.success(), "a2review exit: {status}");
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
fn first_run_onboards_via_filtered_multi_select() {
    let f = Fixture::new();
    fs::write(f.temp.join("auth"), "logged-out\n").unwrap();
    let config = f.temp.join(".config/a2review/config.toml");
    let mut terminal = Terminal::start(f.command_for_default_path());
    terminal.wait_for("브라우저에서 GitHub에 로그인할까요? [y/N]: ");
    assert!(!config.exists());
    terminal.send(b"y\r");
    terminal.wait_for("Search GitHub repositories");
    terminal.send(b"\r");
    terminal.wait_for("Repository keyword");
    terminal.send(b"pick-\r");
    let screen = terminal.wait_for("fixture-user/pick-beta");
    assert!(screen.contains("fixture-org/pick-alpha"), "{screen}");
    assert!(!screen.contains("fixture-org/no-match"), "{screen}");
    terminal.send(b" \x1b[B \r");
    terminal.wait_for("선택: ");
    terminal.quit();

    let cfg = a2review_core::config::Config::load(&config).unwrap();
    let names: Vec<_> = cfg.repos.iter().map(|repo| repo.repo.as_str()).collect();
    assert_eq!(names, ["fixture-org/pick-alpha", "fixture-user/pick-beta"]);
    assert!(cfg.repos.iter().all(
        |repo| repo.enabled && repo.context_mode == a2review_core::model::ContextMode::DiffOnly
    ));
    assert!(
        f.calls().contains("gh api user/repos?affiliation=owner,collaborator,organization_member&sort=pushed&per_page=100 --hostname github.com --paginate --slurp")
    );
}

#[test]
fn ctrl_c_returns_to_menu_without_stopping_background_daemon() {
    let f = Fixture::new();
    f.menu_config();
    let mut terminal = Terminal::start(f.command());
    terminal.wait_for("선택: ");
    terminal.send(b"1\r");
    terminal.wait_for("Foreground watch started");
    terminal.send(b"\x03");
    terminal.wait_for("선택: ");

    terminal.send(b"2\r");
    terminal.wait_for("fixture daemon stream is open");
    let before_detach = f.calls();
    let pid: libc::pid_t = fs::read_to_string(f.temp.join("stream-pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid > 0);
    terminal.send(b"\x03");
    terminal.wait_for("선택: ");
    terminal.quit();

    let after_detach = f.calls();
    assert!(f.temp.join("daemon").exists(), "{after_detach}");
    let detach_calls = after_detach.strip_prefix(&before_detach).unwrap();
    assert!(!detach_calls.contains("bootout"), "{detach_calls}");
    assert!(!detach_calls.contains(" disable "), "{detach_calls}");
    assert!(!detach_calls.contains(" stop "), "{detach_calls}");
    // SAFETY: a signal of 0 only checks existence of the just-launched fixture pid.
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        -1,
        "log fixture survived detach"
    );
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

#[test]
fn interactive_repository_context_toggle_and_removal_return_to_menu() {
    let f = Fixture::new();
    f.menu_config();
    let checkout = f.temp.join("local checkout");
    fs::create_dir(&checkout).unwrap();

    let original = fs::read_to_string(f.config()).unwrap();
    let mut terminal = Terminal::start(f.command());
    terminal.wait_for("선택: ");
    terminal.send(b"6\r");
    terminal.wait_for("Change review context");
    // The prompt draws before it enables raw input. In canonical mode
    // Ctrl+C sends a signal instead of reaching the selector as a key.
    terminal.wait_for_raw_input();
    terminal.send(b"\x03");
    let returned = terminal.wait_for("선택: ");
    assert!(!returned.contains("오류:"), "{returned}");
    assert!(
        returned.contains("\x1b[?25h"),
        "cursor not restored: {returned:?}"
    );
    assert_eq!(fs::read_to_string(f.config()).unwrap(), original);

    terminal.send(b"6\r");
    terminal.wait_for("Change review context");
    terminal.send(b"\x1b[B\x1b[B\x1b[B\r");
    terminal.wait_for("fixture-user/menu [enabled] diff-only");
    terminal.send(b"\r");
    terminal.wait_for("worktree-readonly");
    terminal.send(b"\x1b[B\r");
    terminal.wait_for("Local checkout path");
    terminal.send(format!("  {}  \r", checkout.display()).as_bytes());
    terminal.wait_for("선택: ");
    let cfg = a2review_core::config::Config::load(&f.config()).unwrap();
    assert_eq!(
        cfg.repos[0].context_mode,
        a2review_core::model::ContextMode::WorktreeReadonly
    );
    assert_eq!(cfg.repos[0].local_path.as_deref(), Some(checkout.as_path()));

    terminal.send(b"6\r");
    terminal.wait_for("Change review context");
    terminal.send(b"\x1b[B\x1b[B\r");
    terminal.wait_for("fixture-user/menu [enabled] worktree-readonly");
    terminal.send(b"\r");
    terminal.wait_for("선택: ");
    let cfg = a2review_core::config::Config::load(&f.config()).unwrap();
    assert!(!cfg.repos[0].enabled);

    terminal.send(b"6\r");
    terminal.wait_for("Remove repository");
    terminal.send(b"\x1b[B\r");
    terminal.wait_for("fixture-user/menu [disabled] worktree-readonly");
    terminal.send(b"\r");
    terminal.wait_for("Remove fixture-user/menu from A2Review?");
    terminal.send(b"y\r");
    terminal.wait_for("선택: ");
    terminal.quit();
    let cfg = a2review_core::config::Config::load(&f.config()).unwrap();
    assert!(cfg.repos.is_empty());
}

#[test]
fn termination_cleans_owned_streams_without_stopping_daemon() {
    for (signal, option, ready, pid_path) in [
        (
            libc::SIGTERM,
            b"1\r",
            "Foreground watch started",
            "watch-pid",
        ),
        (
            libc::SIGHUP,
            b"2\r",
            "fixture daemon stream is open",
            "stream-pid",
        ),
    ] {
        let f = Fixture::new();
        f.menu_config();
        fs::write(f.temp.join("daemon"), "already active\n").unwrap();
        let mut terminal = Terminal::start(f.command());
        terminal.wait_for("선택: ");
        terminal.send(option);
        terminal.wait_for(ready);
        let owned_pid = terminal.observe_owned_group(&f.temp.join(pid_path));
        let before = f.calls();

        terminal.signal(signal);
        let status = terminal.wait_exit();
        assert!(
            status.signal() == Some(signal) || status.code() == Some(128 + signal),
            "signal {signal}: {status}",
        );
        // SAFETY: signal 0 checks only the exact, previously observed fixture PID.
        assert_eq!(unsafe { libc::kill(owned_pid, 0) }, -1, "stream survived");
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        assert_eq!(
            fs::read_to_string(f.temp.join("daemon")).unwrap(),
            "already active\n"
        );
        assert_eq!(
            f.calls(),
            before,
            "terminating the UI invoked another command"
        );
    }
}

#[test]
fn watch_reloads_repo_edits_and_exits_without_using_stale_config() {
    let f = Fixture::new();
    let missing_config = f.temp.join("another.toml");
    let missing_calls = f.temp.join("another-calls");
    // Give the two watchers separate state/lock paths so both can poll concurrently.
    fs::write(
        &missing_config,
        "state_dir = 'another-state'\n[[repos]]\nrepo = 'fixture-user/another'\n",
    )
    .unwrap();
    fs::write(
        f.config(),
        concat!(
            "[[repos]]\nrepo = 'fixture-user/disable'\n",
            "[[repos]]\nrepo = 'fixture-user/remove'\n",
            "[[repos]]\nrepo = 'fixture-user/keep'\n",
        ),
    )
    .unwrap();

    let mut direct = f.command();
    direct.args(["watch", "--dry-run", "--verbose", "--interval", "5"]);
    let mut alternate = f.command_for_default_path();
    alternate
        .env("CALLS", &missing_calls)
        .env("WATCH_PID", f.temp.join("another-watch-pid"))
        .arg("--config")
        .arg(&missing_config)
        .args(["watch", "--dry-run", "--verbose", "--interval", "5"]);
    let mut direct = Terminal::start(direct);
    let mut alternate = Terminal::start(alternate);

    direct.wait_for("fixture-user/keep: 0 open PR(s)");
    alternate.wait_for("fixture-user/another: 0 open PR(s)");
    f.ok(&["repo", "disable", "fixture-user/disable"]);
    f.ok(&["repo", "remove", "fixture-user/remove"]);
    fs::remove_file(missing_config).unwrap();

    direct.wait_for("fixture-user/keep: 0 open PR(s)");
    let at_second_tick = f.calls();
    for (repo, expected_count) in [("disable", 1), ("remove", 1), ("keep", 2)] {
        assert_eq!(
            at_second_tick
                .matches(&format!("gh pr list --repo fixture-user/{repo} "))
                .count(),
            expected_count,
            "{at_second_tick}",
        );
    }
    fs::write(f.config(), "repos = [\n").unwrap();
    for (terminal, expected) in [
        (&mut direct, "failed to parse"),
        (&mut alternate, "failed to read"),
    ] {
        assert_eq!(terminal.wait_exit().code(), Some(1));
        let trace = String::from_utf8_lossy(&terminal.buffer);
        assert!(trace.contains(expected), "missing {expected:?} in {trace}");
    }
    assert_eq!(f.calls(), at_second_tick, "poll ran with malformed config");
    let calls = fs::read_to_string(missing_calls).unwrap();
    assert_eq!(
        calls.lines().count(),
        1,
        "poll ran with deleted config: {calls}"
    );
}
