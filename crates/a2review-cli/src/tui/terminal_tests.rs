use super::{Screen, install_panic_hook};
use std::{
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CHILD: &str = "A2REVIEW_PANIC_PTY_TEST_CHILD";
const COOKED: libc::tcflag_t = libc::ICANON | libc::ECHO;

fn settings(fd: libc::c_int) -> libc::termios {
    // SAFETY: tcgetattr writes into valid owned storage.
    unsafe {
        let mut settings = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(fd, &mut settings), 0);
        settings
    }
}

#[test]
fn panic_restores_terminal_without_screen_drop() {
    if std::env::var_os(CHILD).is_some() {
        install_panic_hook();
        let before = settings(libc::STDIN_FILENO);
        assert_eq!(before.c_lflag & COOKED, COOKED);
        let mut screen = Screen(None);
        screen.enter(true).unwrap();
        assert_eq!(settings(libc::STDIN_FILENO).c_lflag & COOKED, 0);
        std::mem::forget(screen);
        assert!(std::panic::catch_unwind(|| panic!("intentional PTY fixture panic")).is_err());
        // Darwin revokes the controlling PTY when the session leader exits.
        let after = settings(libc::STDIN_FILENO);
        assert_eq!(after.c_lflag & COOKED, before.c_lflag & COOKED);
        assert_eq!(after.c_iflag, before.c_iflag);
        assert_eq!(after.c_oflag, before.c_oflag);
        assert_eq!(after.c_cflag, before.c_cflag);
        return;
    }
    // SAFETY: openpty initializes both owned descriptors and reads live window settings.
    let (mut master, slave) = unsafe {
        let (mut m, mut s) = (-1, -1);
        let mut window = libc::winsize {
            ws_row: 26,
            ws_col: 76,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut window
            ),
            0
        );
        assert_eq!(libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        assert_eq!(libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        (File::from_raw_fd(m), File::from_raw_fd(s))
    };
    let mut before = settings(slave.as_raw_fd());
    before.c_lflag |= COOKED;
    // SAFETY: descriptors and termios are initialized and live.
    unsafe {
        assert_eq!(
            libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &before),
            0
        );
        assert_eq!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK),
            0
        );
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "tui::terminal_tests::panic_restores_terminal_without_screen_drop",
            "--nocapture",
        ])
        .env_clear()
        .env(CHILD, "1")
        .env("TERM", "xterm")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::piped());
    // SAFETY: create a separate session with its own controlling terminal before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    let mut buffer = [0; 2048];
    let status = loop {
        match master.read(&mut buffer) {
            Ok(n) => output.extend_from_slice(&buffer[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("PTY read failed: {e}"),
        }
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("PTY panic fixture timed out");
        }
        thread::sleep(Duration::from_millis(10));
    };
    while let Ok(n @ 1..) = master.read(&mut buffer) {
        output.extend_from_slice(&buffer[..n]);
    }
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        status.success(),
        "{stderr}\n{}",
        String::from_utf8_lossy(&output)
    );
    assert!(stderr.contains("intentional PTY fixture panic"), "{stderr}");
    let output = String::from_utf8_lossy(&output);
    for (on, off) in [
        ("\x1b[?1049h", "\x1b[?1049l"),
        ("\x1b[?1000h", "\x1b[?1000l"),
        ("\x1b[?25l", "\x1b[?25h"),
    ] {
        let on_at = output
            .find(on)
            .unwrap_or_else(|| panic!("missing {on:?} in {output:?}"));
        assert!(
            output[on_at + on.len()..].contains(off),
            "missing {off:?} in {output:?}"
        );
    }
}

#[test]
fn updater_failure_leaves_diagnostic_visible_and_identifies_only_rejected_binary() {
    use super::{Capture, Dashboard};
    use std::path::Path;

    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "printf 'A2REVIEW_REJECTED_UPDATE=42:7\nrollback could not be completed\n' >&2; exit 1",
    ]);
    let mut app = Dashboard::new(Path::new("unused"));
    app.updater = Some(Capture::spawn(command, None).unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while app.updater.is_some() {
        app.poll_update();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(app.rejected_update.as_deref(), Some("42:7"));
    assert!(
        !app.state
            .lines
            .iter()
            .any(|line| line.contains("A2REVIEW_REJECTED_UPDATE"))
    );
    assert!(
        app.state.status.contains("rollback could not be completed"),
        "{}",
        app.state.status
    );
}

#[test]
fn an_early_repository_error_reaches_the_output_before_the_refresh_ends() {
    use super::{Dashboard, prs::Refresh};
    use std::path::Path;

    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "printf '[\"demo/down\",\"HTTP 502\",false]\n'; /bin/sleep 0.2; printf '[\"demo/one\",null,false]\n'",
    ]);
    let mut app = Dashboard::new(Path::new("unused"));
    app.refresh = Some(Refresh::spawn(command).unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while app.refresh.is_some() {
        app.poll_refresh();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let shown = app
        .state
        .lines
        .iter()
        .filter(|line| line.contains("demo/down: HTTP 502"))
        .count();
    assert_eq!(shown, 1);
}
