use crate::{A2ReviewError, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct WorktreeGuard {
    local_repo: PathBuf,
    wt_path: PathBuf,
}

impl WorktreeGuard {
    pub fn create(
        local_repo: &Path,
        cache_dir: &Path,
        repo_slug: &str,
        pr_number: u64,
        head_sha: &str,
    ) -> Result<Self> {
        let wt_path = cache_dir
            .join("worktrees")
            .join(repo_slug.replace('/', "__"))
            .join(format!("pr-{pr_number}"));

        if let Some(parent) = wt_path.parent() {
            fs::create_dir_all(parent)?;
        }

        if wt_path.exists() {
            let _ = Command::new("git")
                .args(["worktree", "remove", "--force"])
                .arg(&wt_path)
                .current_dir(local_repo)
                .stdin(Stdio::null())
                .output();
            let _ = fs::remove_dir_all(&wt_path);
        }

        let _ = Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(local_repo)
            .stdin(Stdio::null())
            .output();

        let refspec = format!("+refs/pull/{pr_number}/head:refs/remotes/origin/pr/{pr_number}");
        let fetch = Command::new("git")
            .args(["fetch", "origin", &refspec])
            .current_dir(local_repo)
            .stdin(Stdio::null())
            .output()?;
        if !fetch.status.success() {
            return Err(A2ReviewError::Git(
                String::from_utf8_lossy(&fetch.stderr).trim().to_string(),
            ));
        }

        let add = Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&wt_path)
            .arg(head_sha)
            .current_dir(local_repo)
            .stdin(Stdio::null())
            .output()?;
        if !add.status.success() {
            return Err(A2ReviewError::Git(
                String::from_utf8_lossy(&add.stderr).trim().to_string(),
            ));
        }

        Ok(Self {
            local_repo: local_repo.to_path_buf(),
            wt_path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.wt_path
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(&self.wt_path)
            .current_dir(&self.local_repo)
            .stdin(Stdio::null())
            .output();
        let _ = fs::remove_dir_all(&self.wt_path);
        let _ = Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(&self.local_repo)
            .stdin(Stdio::null())
            .output();
    }
}
