use std::path::Path;

#[derive(Clone, Copy)]
pub(crate) enum CaptureKind {
    Watch,
    Once,
    DryRun,
    Logs,
}

#[cfg(unix)]
pub(crate) use unix::Capture;

#[cfg(not(unix))]
pub(crate) struct Capture;

#[cfg(not(unix))]
impl Capture {
    pub(crate) fn start_update(_config: &Path) -> Result<Self, String> {
        Err("Updates are unavailable for this platform.".into())
    }

    pub(crate) fn start(
        _config: &Path,
        _kind: CaptureKind,
        _generation: Option<&str>,
    ) -> Result<Self, String> {
        Err("Captured streams require Unix process groups; use --plain on this platform.".into())
    }

    pub(crate) fn poll(
        &mut self,
        _stdout: &mut Vec<String>,
        _stderr: &mut Vec<String>,
    ) -> Result<bool, String> {
        Ok(true)
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use crate::stream::finish_group;
    use crate::stream::{log_command, stop_group, watch_command};
    use std::{
        io::{self, Read},
        os::{fd::AsRawFd, unix::process::CommandExt},
        process::{Child, ChildStderr, ChildStdout, ExitStatus, Stdio},
    };

    pub(crate) struct Capture {
        child: Child,
        status: Option<ExitStatus>,
        stdout: Pipe<ChildStdout>,
        stderr: Pipe<ChildStderr>,
        _temp: Option<tempfile::TempDir>,
        terminate_on_drop: bool,
    }

    impl Capture {
        pub(crate) fn start_update(config: &Path) -> Result<Self, String> {
            let mut command =
                std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
            command
                .arg("--config")
                .arg(config)
                .arg("update")
                .env("A2REVIEW_TUI_UPDATE", "1");
            // The update may already be checking a replaced executable. Let it
            // finish or roll back if its dashboard is killed or panics.
            Self::spawn_capture(command, None, false)
        }

        pub(crate) fn start(
            config: &Path,
            kind: CaptureKind,
            generation: Option<&str>,
        ) -> Result<Self, String> {
            let (command, temp) = match kind {
                CaptureKind::Logs => (log_command()?, None),
                kind => {
                    let args: &[_] = match kind {
                        CaptureKind::Watch => &[],
                        CaptureKind::Once => &["--once"],
                        CaptureKind::DryRun => &["--once", "--dry-run"],
                        CaptureKind::Logs => unreachable!(),
                    };
                    let (mut cmd, temp) = watch_command(config, args)?;
                    cmd.env("A2REVIEW_TUI_WATCH", "1");
                    cmd.env_remove("A2REVIEW_TUI_GENERATION");
                    if let Some(generation) = generation {
                        cmd.env("A2REVIEW_TUI_GENERATION", generation);
                    }
                    (cmd, Some(temp))
                }
            };
            Self::spawn(command, temp)
        }

        pub(crate) fn spawn(
            command: std::process::Command,
            temp: Option<tempfile::TempDir>,
        ) -> Result<Self, String> {
            Self::spawn_capture(command, temp, true)
        }

        fn spawn_capture(
            mut command: std::process::Command,
            temp: Option<tempfile::TempDir>,
            terminate_on_drop: bool,
        ) -> Result<Self, String> {
            let mut child = command
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("Could not start stream: {e}"))?;
            let stdout = Pipe::new(child.stdout.take().expect("piped stdout"));
            let stderr = Pipe::new(child.stderr.take().expect("piped stderr"));
            match (stdout, stderr) {
                (Ok(stdout), Ok(stderr)) => Ok(Self {
                    child,
                    status: None,
                    stdout,
                    stderr,
                    _temp: temp,
                    terminate_on_drop,
                }),
                (Err(e), _) | (_, Err(e)) => {
                    if terminate_on_drop {
                        let _ = stop_group(&mut child);
                    }
                    Err(format!("Could not configure stream pipe: {e}"))
                }
            }
        }

        /// Read a bounded batch from both nonblocking pipes; neither output
        /// stream can starve keyboard input or the other pipe.
        pub(crate) fn poll(
            &mut self,
            stdout: &mut Vec<String>,
            stderr: &mut Vec<String>,
        ) -> Result<bool, String> {
            if self.status.is_none() {
                self.status = exited(&mut self.child).map_err(|e| e.to_string())?;
            }
            let ended = self.status.is_some();
            self.stdout.read(stdout, ended).map_err(|e| e.to_string())?;
            self.stderr.read(stderr, ended).map_err(|e| e.to_string())?;
            match self.status.filter(|_| self.stdout.eof && self.stderr.eof) {
                Some(status) if status.success() => Ok(true),
                Some(status) => Err(format!("Stream exited with {status}")),
                None => Ok(false),
            }
        }
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            if self.terminate_on_drop && self.status.is_none() {
                let _ = stop_group(&mut self.child);
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn exited(child: &mut Child) -> io::Result<Option<ExitStatus>> {
        let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
        // Observe exit without releasing the PID/PGID. Descendants may still
        // hold a pipe or continue running even after the main child exits.
        // SAFETY: waitid receives writable initialized siginfo storage.
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(io::Error::other(format!("waitid: {err}")))
            };
        }
        if info.si_signo == 0 {
            return Ok(None);
        }
        finish_group(child).map(Some)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn exited(child: &mut Child) -> io::Result<Option<ExitStatus>> {
        child.try_wait()
    }

    struct Pipe<R> {
        reader: R,
        text: Text,
        eof: bool,
    }

    impl<R: Read + AsRawFd> Pipe<R> {
        fn new(reader: R) -> io::Result<Self> {
            let fd = reader.as_raw_fd();
            // SAFETY: fcntl only operates on the live, owned pipe descriptor.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                reader,
                text: Text::default(),
                eof: false,
            })
        }

        fn read(&mut self, lines: &mut Vec<String>, ended: bool) -> io::Result<()> {
            if self.eof {
                return Ok(());
            }
            let mut bytes = [0; 4096];
            match self.reader.read(&mut bytes) {
                Ok(0) => self.eof = true,
                Ok(n) => self.text.push(&bytes[..n], lines),
                // The leader has finished and its group has been stopped.
                // Don't hang if a process outside the owned group kept a pipe.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.eof = ended,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
            if self.eof {
                self.text.finish(lines);
            }
            Ok(())
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            process::Command,
            thread,
            time::{Duration, Instant},
        };

        #[test]
        fn closing_update_capture_allows_the_child_to_finish() {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "/bin/sleep 0.15; exit 42"]);
            let capture = Capture::spawn_capture(command, None, false).unwrap();
            let pid = i32::try_from(capture.child.id()).unwrap();
            drop(capture);
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut status = 0;
            // SAFETY: status is writable and pid belongs to our own child.
            loop {
                let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
                if result == pid {
                    break;
                }
                assert_eq!(result, 0);
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
            assert!(libc::WIFEXITED(status));
            assert_eq!(libc::WEXITSTATUS(status), 42);
        }

        #[test]
        fn captures_both_pipes_and_reports_child_exit_after_final_line() {
            let mut child = Command::new("/bin/sh")
                .args([
                    "-c",
                    r"printf '\033[32mstdout\033[0m'; printf 'stderr\n' >&2; exit 7",
                ])
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut capture = Capture {
                stdout: Pipe::new(child.stdout.take().unwrap()).unwrap(),
                stderr: Pipe::new(child.stderr.take().unwrap()).unwrap(),
                child,
                status: None,
                _temp: None,
                terminate_on_drop: true,
            };
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match capture.poll(&mut stdout, &mut stderr) {
                    Ok(false) => {
                        assert!(Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => {
                        assert!(error.contains('7'), "{error}");
                        break;
                    }
                    Ok(true) => panic!("child should report exit failure"),
                }
            }
            assert_eq!(stdout, ["stdout"]);
            assert_eq!(stderr, ["stderr"]);
        }
    }
}

const MAX_LINE_BYTES: usize = 4096;

/// Strip terminal commands, preserve printable UTF-8, and cap logical lines.
/// Parser state is kept between reads (including inside OSC/DCS strings).
#[derive(Default)]
struct Text {
    escape: Escape,
    utf8: [u8; 4],
    len: usize,
    expected: usize,
    line: String,
    truncated: bool,
}

#[derive(Default)]
enum Escape {
    #[default]
    Ground,
    Esc,
    Intermediate,
    Csi,
    String {
        osc: bool,
        esc: bool,
    },
}

impl Text {
    fn push(&mut self, bytes: &[u8], lines: &mut Vec<String>) {
        for &byte in bytes {
            if self.len > 0 {
                if (0x80..=0xbf).contains(&byte) {
                    self.utf8[self.len] = byte;
                    self.len += 1;
                    if self.len == self.expected {
                        let ch = std::str::from_utf8(&self.utf8[..self.len])
                            .ok()
                            .and_then(|s| s.chars().next())
                            .unwrap_or('�');
                        self.len = 0;
                        self.character(ch, lines);
                    }
                    continue;
                }
                self.len = 0;
                self.character('�', lines);
            }
            self.expected = match byte {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 0,
            };
            if self.expected > 0 {
                self.utf8[0] = byte;
                self.len = 1;
            } else {
                // Only ASCII is decoded directly. Standalone continuation bytes
                // are invalid UTF-8, even when they numerically match C1 controls.
                let ch = if byte.is_ascii() {
                    char::from(byte)
                } else {
                    '�'
                };
                self.character(ch, lines);
            }
        }
    }

    fn character(&mut self, ch: char, lines: &mut Vec<String>) {
        use Escape::*;
        self.escape = match self.escape {
            String { osc, esc } => match ch {
                '\u{009c}' => Ground,
                '\u{0007}' if osc => Ground,
                '\\' if esc => Ground,
                _ => String {
                    osc,
                    esc: ch == '\u{001b}',
                },
            },
            _ if ch == '\u{001b}' => Esc,
            _ if ch == '\u{009b}' => Csi,
            _ if matches!(ch, '\u{0090}' | '\u{0098}' | '\u{009d}'..='\u{009f}') => String {
                osc: ch == '\u{009d}',
                esc: false,
            },
            Esc => match ch {
                '[' => Csi,
                ']' | 'P' | 'X' | '^' | '_' => String {
                    osc: ch == ']',
                    esc: false,
                },
                ' '..='/' => Intermediate,
                _ => Ground,
            },
            Intermediate if (' '..='/').contains(&ch) => Intermediate,
            Csi if (' '..='?').contains(&ch) => Csi,
            Ground => {
                match ch {
                    '\n' => self.emit(lines),
                    '\t' => self.append(' '),
                    _ if !ch.is_control() => self.append(ch),
                    _ => {}
                }
                Ground
            }
            _ => Ground,
        };
    }

    fn append(&mut self, ch: char) {
        if self.line.len() + ch.len_utf8() > MAX_LINE_BYTES {
            self.truncated = true;
        } else if !self.truncated {
            self.line.push(ch);
        }
    }

    fn emit(&mut self, lines: &mut Vec<String>) {
        if self.truncated {
            self.line.push('…');
            self.truncated = false;
        }
        lines.push(std::mem::take(&mut self.line));
    }

    fn finish(&mut self, lines: &mut Vec<String>) {
        if self.len > 0 {
            self.character('�', lines);
            self.len = 0;
        }
        if !self.line.is_empty() {
            self.emit(lines);
        }
    }
}

/// Sanitize other single-line labels using the same parser.
pub(crate) fn sanitize_line(value: &str) -> String {
    let mut text = Text::default();
    let mut lines = Vec::new();
    for ch in value.chars().take(MAX_LINE_BYTES) {
        text.character(if ch == '\n' { ' ' } else { ch }, &mut lines);
    }
    text.finish(&mut lines);
    lines.pop().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_split_controls_and_retains_split_utf8() {
        let mut text = Text::default();
        let mut lines = Vec::new();
        for chunk in [
            b"\x1b[31m\xec".as_slice(),
            b"\x95\x88\x1b]52;c;hidden\x1b",
            b"\\\xc2\x90ignored\xc2\x9c\xc2\x9b2J!\r\n",
            b"tail",
        ] {
            text.push(chunk, &mut lines);
        }
        text.finish(&mut lines);
        assert_eq!(lines, ["안!", "tail"]);
    }

    #[test]
    fn malformed_c1_bytes_do_not_start_control_sequences_or_hide_the_next_line() {
        let mut text = Text::default();
        let mut lines = Vec::new();
        text.push(b"\x90dcs\x9b2J\x9dosc\nvisible\x80\x9f\n", &mut lines);
        assert_eq!(lines, ["�dcs�2J�osc", "visible��"]);
    }

    #[test]
    fn bounds_unterminated_lines_and_control_strings() {
        let mut text = Text::default();
        let mut lines = Vec::new();
        for _ in 0..64 {
            text.push(&[b'x'; 1024], &mut lines);
        }
        assert!(lines.is_empty());
        assert_eq!(text.line.len(), MAX_LINE_BYTES);
        text.push(b"\n\x1b]8;;", &mut lines);
        for _ in 0..64 {
            text.push(&[b'y'; 1024], &mut lines);
        }
        text.push(b"\x07visible", &mut lines);
        text.finish(&mut lines);
        assert_eq!(lines[0].len(), MAX_LINE_BYTES + '…'.len_utf8());
        assert_eq!(lines[1], "visible");
    }
}
