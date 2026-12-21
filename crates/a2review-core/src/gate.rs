//! Fixed offline checks; a no-checkout worktree is not an OS sandbox.
use crate::config::RepoConfig;
use crate::{A2ReviewError, Result};
use std::path::Path;

pub struct GateOutcome {
    pub check_results: Vec<String>,
    pub diff: String,
}

pub fn run_checks(
    repo: &RepoConfig,
    state_dir: &Path,
    head: &str,
    base: &str,
    is_cross_repository: bool,
    max_diff_chars: usize,
) -> Result<GateOutcome> {
    if repo.deterministic_checks.is_empty() {
        return Err(failure("deterministic checks were not configured"));
    }
    read_pinned_diff(
        repo,
        state_dir,
        head,
        base,
        is_cross_repository,
        max_diff_chars,
    )
}

/// Resolve review context without checking out or executing PR files.
pub fn read_pinned_diff(
    repo: &RepoConfig,
    state_dir: &Path,
    head: &str,
    base: &str,
    is_cross_repository: bool,
    max_diff_chars: usize,
) -> Result<GateOutcome> {
    repo.validate_gate_config()?;
    if repo.context_mode != crate::model::ContextMode::WorktreeReadonly
        || !repo.local_path.as_deref().is_some_and(Path::is_absolute)
        || !crate::config::is_repo_slug(&repo.repo)
        || is_cross_repository
        || ![head, base]
            .iter()
            .all(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || max_diff_chars == 0
    {
        return Err(failure(
            "worktree-readonly requires a confirmed same-repository PR, a local checkout and exact base/head commits",
        ));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return supported::run(repo, state_dir, head, base, max_diff_chars);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = state_dir;
        Err(failure(
            "this runtime does not support deterministic checks",
        ))
    }
}

fn failure(message: &str) -> A2ReviewError {
    A2ReviewError::Git(format!("deterministic gate: {message}"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod supported {
    use super::*;
    use crate::config::DeterministicCheck;
    use std::fs;
    use std::io::{self, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    const TIME_LIMIT: Duration = Duration::from_secs(20);
    const MAX_CONFIG_BYTES: u64 = 1_048_576;
    const MAX_DIFF_BYTES: usize = 1_048_576;

    pub(super) fn run(
        repo: &RepoConfig,
        state_dir: &Path,
        head: &str,
        base: &str,
        max_diff_chars: usize,
    ) -> Result<GateOutcome> {
        let local = repo
            .local_path
            .as_deref()
            .ok_or_else(|| failure("missing local checkout"))?
            .canonicalize()
            .map_err(|_| failure("cannot resolve the local checkout"))?;
        let git_dir = local.join(".git");
        let objects = git_dir.join("objects");
        let info = objects.join("info");
        let pack = objects.join("pack");
        for directory in [&git_dir, &objects, &info, &pack] {
            if !fs::symlink_metadata(directory).is_ok_and(|m| m.is_dir()) {
                return Err(failure(
                    "local checkout must have ordinary standalone Git directories",
                ));
            }
        }
        for path in [
            git_dir.join("shallow"),
            info.join("alternates"),
            info.join("http-alternates"),
        ] {
            if !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                return Err(failure(
                    "a standalone full clone without alternates is required",
                ));
            }
        }
        for (n, item) in fs::read_dir(pack)
            .map_err(|_| failure("cannot read local pack metadata"))?
            .enumerate()
        {
            if n >= 4096 {
                return Err(failure(
                    "local object pack listing exceeds the safety limit",
                ));
            }
            let item = item.map_err(|_| failure("cannot read local pack metadata"))?;
            if item.path().extension().is_some_and(|ext| ext == "promisor")
                || !item.file_type().is_ok_and(|t| t.is_file())
            {
                return Err(failure(
                    "partial clones and symlink pack files are unsupported",
                ));
            }
        }
        let config = git_dir.join("config");
        if !fs::symlink_metadata(&config).is_ok_and(|m| m.is_file() && m.len() <= MAX_CONFIG_BYTES)
        {
            return Err(failure("local Git config must be a bounded ordinary file"));
        }

        fs::create_dir_all(state_dir)
            .map_err(|_| failure("cannot prepare private gate directory"))?;
        let state = state_dir
            .canonicalize()
            .map_err(|_| failure("cannot resolve the state directory"))?;
        if state.to_str().is_none_or(|v| v.contains([':', '\n', '\r'])) {
            return Err(failure(
                "state directory cannot be used safely for private Git metadata",
            ));
        }
        let temporary = tempfile::Builder::new()
            .prefix("gate-")
            .tempdir_in(state)
            .map_err(|_| failure("cannot create temporary gate directory"))?;
        let temp = temporary.path();
        let deadline = Instant::now() + TIME_LIMIT;

        let mut origin = git(temp);
        origin
            .args(["config", "--null", "--no-includes", "--file"])
            .arg(config)
            .args(["--get-all", "remote.origin.url"]);
        let origin = run_git(origin, deadline, 1024)?;
        if origin.code != Some(0) || !origin_matches(&origin.stdout, &repo.repo) {
            return Err(failure(
                "configured local origin must match the GitHub repository",
            ));
        }

        // Only share Git objects. No source config, filters, hooks or refs are
        // present in this fresh repository. Git never checks out PR files.
        let private = temp.join("git");
        let worktree = temp.join("worktree");
        let mut init = git(temp);
        init.args([
            "init",
            "--quiet",
            "--bare",
            "--template=",
            "--object-format=sha1",
        ])
        .arg(&private);
        ok(init, deadline, "cannot initialize private Git metadata")?;
        let path = objects
            .to_str()
            .filter(|s| !s.starts_with('"') && !s.contains(['\n', '\r']))
            .ok_or_else(|| failure("local object store path cannot be represented safely"))?;
        fs::write(private.join("objects/info/alternates"), format!("{path}\n"))
            .map_err(|_| failure("cannot attach the local object store"))?;

        for sha in [head, base] {
            let mut read = git(temp);
            read.arg("--git-dir")
                .arg(&private)
                .args(["cat-file", "-t", sha]);
            let outcome = run_git(read, deadline, 1024)?;
            if outcome.code != Some(0) || outcome.stdout != b"commit\n" {
                return Err(failure(
                    "exact base/head commit objects must be synced to the local checkout outside A2Review",
                ));
            }
        }
        let mut prepare = git(temp);
        prepare
            .arg("--git-dir")
            .arg(&private)
            .args([
                "worktree",
                "add",
                "--quiet",
                "--no-checkout",
                "--detach",
                "--",
            ])
            .arg(&worktree)
            .arg(head);
        ok(
            prepare,
            deadline,
            "cannot create private no-checkout worktree",
        )?;

        let mut merge_base = git(temp);
        merge_base
            .arg("-C")
            .arg(&worktree)
            .args(["merge-base", "--all", base, head]);
        let merge_base = run_git(merge_base, deadline, 1024)?;
        let merge_sha = std::str::from_utf8(&merge_base.stdout)
            .ok()
            .and_then(|sha| sha.strip_suffix('\n'))
            .filter(|sha| {
                merge_base.code == Some(0)
                    && sha.len() == 40
                    && sha.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or_else(|| failure("exact base/head must have a single common merge base"))?;

        let diff_command = |whitespace: bool| {
            let mut cmd = git(temp);
            cmd.arg("-C").arg(&worktree).args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-color",
                "--ignore-submodules=none",
                "--submodule=short",
            ]);
            if whitespace {
                cmd.arg("--check");
            }
            cmd.args([merge_sha, head, "--"]);
            cmd
        };
        let output = run_git(
            diff_command(false),
            deadline,
            max_diff_chars.saturating_mul(4).min(MAX_DIFF_BYTES),
        )?;
        if output.code != Some(0) {
            return Err(failure("could not read the exact pinned review diff"));
        }
        let diff = String::from_utf8_lossy(&output.stdout).into_owned();
        if diff.chars().count() > max_diff_chars {
            return Err(failure("pinned diff exceeds max_diff_chars"));
        }
        if diff.is_empty() {
            // The diff succeeded and there is nothing to check or review.
            return Ok(GateOutcome {
                diff,
                check_results: Vec::new(),
            });
        }
        let mut check_results = Vec::new();
        for check in &repo.deterministic_checks {
            match check {
                DeterministicCheck::DiffWhitespace => {
                    match run_git(diff_command(true), deadline, 0)?.code {
                        Some(0) => check_results.push("diff-whitespace: PASS".to_string()),
                        Some(2) => return Err(failure("diff-whitespace found whitespace errors")),
                        _ => return Err(failure("diff-whitespace could not complete")),
                    }
                }
            }
        }
        // Both metadata and its worktree live inside this private temporary
        // directory; RAII removes them without modifying the source clone.
        Ok(GateOutcome {
            check_results,
            diff,
        })
    }

    fn origin_matches(raw: &[u8], slug: &str) -> bool {
        let Ok(raw) = std::str::from_utf8(raw) else {
            return false;
        };
        let Some(url) = raw.strip_suffix('\0') else {
            return false;
        };
        [
            "https://github.com/",
            "git@github.com:",
            "ssh://git@github.com/",
        ]
        .iter()
        .any(|prefix| {
            [format!("{prefix}{slug}"), format!("{prefix}{slug}.git")]
                .iter()
                .any(|expected| expected.eq_ignore_ascii_case(url))
        })
    }

    fn git(temp: &Path) -> Command {
        let mut cmd = Command::new("/usr/bin/git");
        cmd.current_dir(temp)
            .env_clear()
            .env("HOME", temp)
            .env("XDG_CONFIG_HOME", temp)
            .env("PATH", "/usr/bin:/bin")
            .env(
                "GIT_CEILING_DIRECTORIES",
                temp.parent().expect("temporary gate parent"),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--no-pager",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.attributesFile=/dev/null",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    struct Outcome {
        code: Option<i32>,
        stdout: Vec<u8>,
    }

    fn ok(command: Command, deadline: Instant, message: &str) -> Result<()> {
        if run_git(command, deadline, 0)?.code != Some(0) {
            return Err(failure(message));
        }
        Ok(())
    }

    fn run_git(mut cmd: Command, deadline: Instant, cap: usize) -> Result<Outcome> {
        if Instant::now() >= deadline {
            return Err(failure("Git exceeded the time limit"));
        }
        cmd.process_group(0).stdout(if cap > 0 {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd
            .spawn()
            .map_err(|_| failure("trusted system Git unavailable"))?;
        let mut pipe = child.stdout.take();
        let mut stdout = Vec::new();
        if let Some(output) = &pipe {
            let fd = output.as_raw_fd();
            // Capture only a bounded amount and never wait on an inherited pipe.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                kill_and_wait(&mut child);
                return Err(failure("cannot configure bounded Git output capture"));
            }
        }
        loop {
            if let Some(output) = &mut pipe {
                let mut chunk = [0u8; 8192];
                match output.read(&mut chunk) {
                    Ok(0) => pipe = None,
                    Ok(n) if stdout.len() + n <= cap && Instant::now() < deadline => {
                        stdout.extend_from_slice(&chunk[..n]);
                        continue;
                    }
                    Ok(_) => {
                        kill_and_wait(&mut child);
                        return Err(failure("Git output exceeds the gate output or time limit"));
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(_) => {
                        kill_and_wait(&mut child);
                        return Err(failure("could not read bounded Git output"));
                    }
                }
            }
            if pipe.is_none() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        return Ok(Outcome {
                            code: status.code(),
                            stdout,
                        });
                    }
                    Ok(None) => {}
                    Err(_) => {
                        kill_and_wait(&mut child);
                        return Err(failure("could not monitor Git"));
                    }
                }
            }
            if Instant::now() >= deadline {
                kill_and_wait(&mut child);
                return Err(failure("Git exceeded the time limit"));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill_and_wait(child: &mut Child) {
        // SAFETY: process_group(0) creates a process group led by the child;
        // because the child is not reaped, its PID cannot have been reused.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.wait();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fixed_runner_rejects_excess_output_and_times_out() {
            let mut verbose = Command::new("/bin/echo");
            verbose.arg("synthetic-only");
            let overflow = run_git(verbose, Instant::now() + TIME_LIMIT, 2)
                .err()
                .unwrap();
            assert!(overflow.to_string().contains("output"));
            assert!(!overflow.to_string().contains("synthetic-only"));

            let mut slow = Command::new("/bin/sleep");
            slow.arg("2");
            let started = Instant::now();
            let timeout = run_git(slow, started + Duration::from_millis(50), 0)
                .err()
                .unwrap();
            assert!(timeout.to_string().contains("time limit"));
            assert!(started.elapsed() < Duration::from_secs(2));
        }

        #[test]
        fn origin_rejects_ambiguous_or_credential_bearing_urls() {
            assert!(origin_matches(
                b"https://github.com/owner/repo.git\0",
                "owner/repo"
            ));
            assert!(origin_matches(
                b"git@github.com:Owner/Repo.git\0",
                "owner/repo"
            ));
            assert!(!origin_matches(
                b"https://github.com/owner/repo.git\0https://github.com/other/repo.git\0",
                "owner/repo"
            ));
            assert!(!origin_matches(
                b"https://fixture@github.com/owner/repo.git\0",
                "owner/repo"
            ));
        }
    }
}
