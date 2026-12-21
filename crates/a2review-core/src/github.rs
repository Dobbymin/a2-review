use crate::model::PrInfo;
use crate::{A2ReviewError, Result};
use std::fs;
use std::process::{Command, Stdio};

const PR_JSON_FIELDS: &str = "number,title,body,isDraft,isCrossRepository,headRefOid,headRefName,baseRefName,changedFiles,labels,files,comments,commits";

pub struct GhClient {
    bin: String,
}

impl GhClient {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    pub fn list_open_prs(&self, repo: &str) -> Result<Vec<PrInfo>> {
        let out = Command::new(&self.bin)
            .args([
                "pr",
                "list",
                "--repo",
                repo,
                "--state",
                "open",
                "--limit",
                "30",
                "--json",
                PR_JSON_FIELDS,
            ])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    pub fn view_pr(&self, repo: &str, pr_number: u64) -> Result<PrInfo> {
        let num = pr_number.to_string();
        let out = Command::new(&self.bin)
            .args(["pr", "view", &num, "--repo", repo, "--json", PR_JSON_FIELDS])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    pub fn fetch_head_sha(&self, repo: &str, pr_number: u64) -> Result<String> {
        let num = pr_number.to_string();
        let out = Command::new(&self.bin)
            .args(["pr", "view", &num, "--repo", repo, "--json", "headRefOid"])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct HeadOnly {
            head_ref_oid: String,
        }
        let parsed: HeadOnly = serde_json::from_slice(&out.stdout)?;
        Ok(parsed.head_ref_oid.to_lowercase())
    }

    pub fn fetch_pr_diff(&self, repo: &str, pr_number: u64, max_chars: usize) -> Result<String> {
        let num = pr_number.to_string();
        let out = Command::new(&self.bin)
            .args(["pr", "diff", &num, "--repo", repo])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        let mut diff = String::from_utf8_lossy(&out.stdout).into_owned();
        if diff.chars().count() > max_chars {
            diff = diff.chars().take(max_chars).collect();
            diff.push_str(&format!("\n\n... [diff truncated at {max_chars} chars]"));
        }
        Ok(diff)
    }

    pub fn post_comment(&self, repo: &str, pr_number: u64, body: &str) -> Result<()> {
        let tmp = std::env::temp_dir().join(format!(
            "a2review-comment-{}-{}.md",
            std::process::id(),
            pr_number
        ));
        fs::write(&tmp, body)?;
        let num = pr_number.to_string();
        let res = Command::new(&self.bin)
            .args(["pr", "comment", &num, "--repo", repo, "--body-file"])
            .arg(&tmp)
            .stdin(Stdio::null())
            .output();
        let _ = fs::remove_file(&tmp);
        let out = res?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }
}
