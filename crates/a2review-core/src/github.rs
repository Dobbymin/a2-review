use crate::config::is_repo_slug;
use crate::model::PrInfo;
use crate::{A2ReviewError, Result};
use std::collections::{HashMap, HashSet};
#[cfg(all(test, unix))]
use std::fs;
use std::io;
use std::process::{Command, Stdio};

/// `list_open_prs` returns at most this many PRs.
pub const OPEN_PR_LIMIT: usize = 30;
const PR_JSON_FIELDS: &str = "number,author,title,body,isDraft,isCrossRepository,headRefOid,headRefName,baseRefOid,baseRefName,changedFiles,labels,files,comments,commits";
const GITHUB_HOST: &str = "github.com";
const REPOSITORIES_ENDPOINT: &str =
    "user/repos?affiliation=owner,collaborator,organization_member&sort=pushed&per_page=100";
const MISSING_GH: &str =
    "GitHub CLI (gh) was not found. Install it from https://cli.github.com/ and try again.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStatus {
    Missing,
    LoggedOut,
    LoggedIn(String),
}

#[derive(serde::Deserialize)]
struct AuthReport {
    hosts: HashMap<String, Vec<AuthAccount>>,
}

#[derive(serde::Deserialize)]
struct AuthAccount {
    active: bool,
    state: String,
    #[serde(default)]
    login: String,
    #[serde(default)]
    error: String,
}

pub struct GhClient {
    bin: String,
}

impl GhClient {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.bin);
        // Unqualified owner/repo must use the same host as the account and repository picker.
        // Don't emit verbose API traffic even if debug output is enabled for other gh commands.
        command
            .env("GH_HOST", GITHUB_HOST)
            .env_remove("GH_DEBUG")
            .env_remove("DEBUG");
        command
    }

    pub fn auth_status(&self) -> Result<AuthStatus> {
        // gh omits the token from JSON unless explicitly requested. Never echo the status report.
        let out = match self
            .command()
            .args([
                "auth",
                "status",
                "--active",
                "--hostname",
                GITHUB_HOST,
                "--json",
                "hosts",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) => out,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AuthStatus::Missing),
            Err(e) => return Err(e.into()),
        };
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                "Could not check GitHub login. This check requires gh 2.81 or newer.".into(),
            ));
        }
        let report: AuthReport = serde_json::from_slice(&out.stdout).map_err(|_| {
            A2ReviewError::GitHub("gh returned an unrecognized authentication status.".into())
        })?;
        let active = report
            .hosts
            .get(GITHUB_HOST)
            .into_iter()
            .flatten()
            .find(|account| account.active);
        match active {
            None => Ok(AuthStatus::LoggedOut),
            Some(account) if account.state == "success" && valid_login(&account.login) => {
                Ok(AuthStatus::LoggedIn(account.login.clone()))
            }
            Some(account)
                if account.state == "refresh_expired"
                    || (account.state == "error"
                        && (account.error.starts_with("HTTP 401 ")
                            || account.error.starts_with("HTTP 401:"))) =>
            {
                Ok(AuthStatus::LoggedOut)
            }
            Some(_) => Err(A2ReviewError::GitHub(
                "Could not verify GitHub login. Check your connection and run gh auth status."
                    .into(),
            )),
        }
    }

    pub fn auth_login(&self) -> Result<()> {
        self.interactive_auth(
            &[
                "auth",
                "login",
                "--web",
                "--hostname",
                GITHUB_HOST,
                "--skip-ssh-key",
            ],
            "login",
        )
    }

    pub fn auth_logout(&self) -> Result<()> {
        self.interactive_auth(&["auth", "logout", "--hostname", GITHUB_HOST], "logout")
    }

    fn interactive_auth(&self, args: &[&str], operation: &str) -> Result<()> {
        // Keep terminal I/O with gh: its prompts and one-time browser code are not captured.
        let status = self.command().args(args).status().map_err(map_missing_gh)?;
        if !status.success() {
            return Err(A2ReviewError::GitHub(format!(
                "GitHub {operation} did not complete."
            )));
        }
        Ok(())
    }

    pub fn repositories(&self) -> Result<Vec<String>> {
        let out = self
            .command()
            .args([
                "api",
                REPOSITORIES_ENDPOINT,
                "--hostname",
                GITHUB_HOST,
                "--paginate",
                "--slurp",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(map_missing_gh)?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                "Could not list accessible repositories. Check GitHub authorization and connectivity, or enter owner/repo manually.".into(),
            ));
        }
        #[derive(serde::Deserialize)]
        struct Repository {
            #[serde(default)]
            full_name: String,
        }
        let pages: Vec<Vec<Repository>> = serde_json::from_slice(&out.stdout).map_err(|_| {
            A2ReviewError::GitHub("gh returned an unrecognized repository list.".into())
        })?;
        let mut seen = HashSet::new();
        Ok(pages
            .into_iter()
            .flatten()
            .map(|repo| repo.full_name)
            .filter(|name| is_repo_slug(name) && seen.insert(name.to_ascii_lowercase()))
            .collect())
    }

    pub fn list_open_prs(&self, repo: &str) -> Result<Vec<PrInfo>> {
        let out = self
            .command()
            .args([
                "pr",
                "list",
                "--repo",
                repo,
                "--state",
                "open",
                "--limit",
                &OPEN_PR_LIMIT.to_string(),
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
        let out = self
            .command()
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

    /// Open the PR page in the user's browser. May block until the browser exits.
    pub fn open_pr(&self, repo: &str, pr_number: u64) -> Result<()> {
        let num = pr_number.to_string();
        let out = self
            .command()
            .args(["pr", "view", &num, "--repo", repo, "--web"])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }

    pub fn fetch_head_sha(&self, repo: &str, pr_number: u64) -> Result<String> {
        let num = pr_number.to_string();
        let out = self
            .command()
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
        let out = self
            .command()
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
        use std::io::Write;
        let mut tmp = tempfile::NamedTempFile::new()?;
        tmp.write_all(body.as_bytes())?;
        tmp.flush()?;
        let num = pr_number.to_string();
        let out = self
            .command()
            .args(["pr", "comment", &num, "--repo", repo, "--body-file"])
            .arg(tmp.path())
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(A2ReviewError::GitHub(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }
}

fn map_missing_gh(err: io::Error) -> A2ReviewError {
    if err.kind() == io::ErrorKind::NotFound {
        A2ReviewError::GitHub(MISSING_GH.into())
    } else {
        err.into()
    }
}

fn valid_login(login: &str) -> bool {
    let name = login.strip_suffix("[bot]").unwrap_or(login);
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct GhFixture {
        dir: PathBuf,
    }

    impl GhFixture {
        fn new(script: &str) -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "a2review-gh-fixture-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            let mut script_file = tempfile::NamedTempFile::new_in(&dir).unwrap();
            writeln!(script_file, "#!/bin/sh\n{script}").unwrap();
            script_file
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o700))
                .unwrap();
            // Do not publish the executable pathname while the inode is open
            // for writing; an overlapping fork/exec may otherwise see ETXTBSY.
            script_file
                .into_temp_path()
                .persist(dir.join("gh"))
                .unwrap();
            Self { dir }
        }

        fn client(&self) -> GhClient {
            GhClient::new(self.dir.join("gh").to_string_lossy())
        }
    }

    impl Drop for GhFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn auth_status_selects_active_account_on_github() {
        let fixture = GhFixture::new(
            r#"[ "$*" = "auth status --active --hostname github.com --json hosts" ] || exit 2
printf '%s\n' '{"hosts":{"example.com":[{"active":true,"state":"success","login":"other"}],"github.com":[{"active":false,"state":"success","login":"inactive"},{"active":true,"state":"success","login":"principal_example"}]}}'"#,
        );
        assert_eq!(
            fixture.client().auth_status().unwrap(),
            AuthStatus::LoggedIn("principal_example".into())
        );
    }

    #[test]
    fn auth_status_distinguishes_missing_logged_out_and_verification_failure() {
        let fixture = GhFixture::new("printf '%s\\n' '{\"hosts\":{}}'");
        assert_eq!(
            GhClient::new(fixture.dir.join("absent").to_string_lossy())
                .auth_status()
                .unwrap(),
            AuthStatus::Missing
        );
        assert_eq!(
            fixture.client().auth_status().unwrap(),
            AuthStatus::LoggedOut
        );
        let invalid = GhFixture::new(
            r#"printf '%s\n' '{"hosts":{"github.com":[{"active":true,"state":"error","error":"HTTP 401 (https://api.github.com/)"}]}}'"#,
        );
        assert_eq!(
            invalid.client().auth_status().unwrap(),
            AuthStatus::LoggedOut
        );
        let outage = GhFixture::new(
            r#"printf '%s\n' '{"hosts":{"github.com":[{"active":true,"state":"error","error":"HTTP 503 confidential-diagnostic"}]}}'"#,
        );
        let error = outage.client().auth_status().unwrap_err().to_string();
        assert!(error.contains("Could not verify"));
        assert!(!error.contains("confidential-diagnostic"));
    }

    #[test]
    fn browser_login_and_logout_are_delegated_to_gh() {
        let fixture = GhFixture::new(
            r#"case "$*" in
  'auth login --web --hostname github.com --skip-ssh-key'|'auth logout --hostname github.com') exit 0 ;;
  *) exit 2 ;;
esac"#,
        );
        fixture.client().auth_login().unwrap();
        fixture.client().auth_logout().unwrap();
    }

    #[test]
    fn repositories_keep_order_across_pages_ignore_malformed_names_and_dedupe() {
        let fixture = GhFixture::new(
            r#"[ "$*" = "api user/repos?affiliation=owner,collaborator,organization_member&sort=pushed&per_page=100 --hostname github.com --paginate --slurp" ] || exit 2
printf '%s\n' '[[{"full_name":"person/demo"},{"full_name":"bad/../repo"}],[{"full_name":"PERSON/DEMO"},{"full_name":"my-org/.github"},{"full_name":"managed_user/folder"},{"full_name":"my-org/.."}]]'"#,
        );
        assert_eq!(
            fixture.client().repositories().unwrap(),
            ["person/demo", "my-org/.github", "managed_user/folder"]
        );
    }
}
