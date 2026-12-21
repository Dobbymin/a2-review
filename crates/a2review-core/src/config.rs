use crate::model::{ContextMode, ModelFamily};
use crate::{A2ReviewError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterKind {
    Claude,
    Codex,
    Gemini,
    Agy,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewerProfile {
    pub id: String,
    pub adapter: AdapterKind,
    pub family: ModelFamily,
    pub model: String,
    #[serde(default)]
    pub bin: Option<String>,
    #[serde(default)]
    pub args_template: Vec<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    pub repo: String,
    #[serde(default)]
    pub local_path: Option<PathBuf>,
    #[serde(default)]
    pub context_mode: ContextMode,
    #[serde(default)]
    pub allowed_reviewers: Vec<String>,
    #[serde(default)]
    pub allow_fork_prs: bool,
    #[serde(default)]
    pub review_unknown: Option<bool>,
    #[serde(default)]
    pub max_reviews_per_day: Option<u32>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_policy_version")]
    pub policy_version: String,
    #[serde(default = "default_gh_bin")]
    pub gh_bin: String,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_max_rereviews")]
    pub max_rereviews_per_pr: usize,
    #[serde(default = "default_max_diff_chars")]
    pub max_diff_chars: usize,
    #[serde(default)]
    pub review_unknown: bool,
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
    #[serde(default)]
    pub reviewers: Vec<ReviewerProfile>,
    #[serde(default)]
    pub repos: Vec<RepoConfig>,
}

fn default_policy_version() -> String {
    "v1".to_string()
}
fn default_gh_bin() -> String {
    "gh".to_string()
}
fn default_poll_interval() -> u64 {
    60
}
fn default_max_rereviews() -> usize {
    2
}
fn default_max_diff_chars() -> usize {
    80_000
}
fn default_timeout_secs() -> u64 {
    300
}
fn default_true() -> bool {
    true
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_config_path() -> PathBuf {
    home_dir()
        .join(".config")
        .join("a2review")
        .join("config.toml")
}

pub fn default_state_dir() -> PathBuf {
    home_dir().join(".cache").join("a2review")
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    if let Ok(stripped) = path.strip_prefix("~") {
        home_dir().join(stripped)
    } else {
        path.to_path_buf()
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            A2ReviewError::Config(format!("failed to read {}: {e}", path.display()))
        })?;
        let mut cfg: Self = toml::from_str(&raw).map_err(|e| {
            A2ReviewError::Config(format!("failed to parse {}: {e}", path.display()))
        })?;
        cfg.state_dir = expand_tilde(&cfg.state_dir);
        for repo in &mut cfg.repos {
            if let Some(p) = &repo.local_path {
                repo.local_path = Some(expand_tilde(p));
            }
        }
        Ok(cfg)
    }
}

pub fn default_config_toml(repo: Option<&str>, local_path: Option<&str>) -> String {
    let repo_str = repo.unwrap_or("owner/repo");
    let local_line = match local_path {
        Some(p) => format!("local_path = \"{p}\""),
        None => "# local_path = \"/path/to/local/checkout\" # required only for worktree-readonly"
            .to_string(),
    };
    format!(
        r#"# A2Review configuration (Auto to Review & AI to Review)
policy_version = "v1"
gh_bin = "gh"
poll_interval_secs = 60
max_rereviews_per_pr = 2
max_diff_chars = 80000
review_unknown = false
state_dir = "~/.cache/a2review"

# Reviewers are matched by model family (NOT CLI binary name).
# Order defines priority when multiple cross-model reviewers are eligible.
[[reviewers]]
id = "agy-gemini"
adapter = "agy"
family = "gemini"
model = "gemini-4-neon-medium"
timeout_secs = 300
enabled = true

[[reviewers]]
id = "gemini-cli"
adapter = "gemini"
family = "gemini"
model = "gemini-2.5-pro"
timeout_secs = 300
enabled = false

[[reviewers]]
id = "claude-code"
adapter = "claude"
family = "claude"
model = "claude-sonnet-4-5"
timeout_secs = 300
enabled = true

[[reviewers]]
id = "codex-cli"
adapter = "codex"
family = "gpt"
model = "gpt-5-codex"
timeout_secs = 300
enabled = true

# Custom CLI adapter example:
# [[reviewers]]
# id = "my-local-llm"
# adapter = "custom"
# family = {{ custom = "local-llama" }}
# model = "qwen3-coder"
# bin = "my-cli"
# args_template = ["review", "--model", "{{model}}", "--prompt-file", "{{prompt_file}}"]
# timeout_secs = 300
# enabled = false

[[repos]]
repo = "{repo_str}"
{local_line}
context_mode = "diff-only" # "diff-only" (safe default) or "worktree-readonly"
allowed_reviewers = []     # empty = allow all enabled cross-model reviewers
allow_fork_prs = false
# max_reviews_per_day = 30
enabled = true
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_toml_parses_cleanly() {
        let raw = default_config_toml(Some("owner/demo"), None);
        let cfg: Config = toml::from_str(&raw).expect("default config must parse");
        assert_eq!(cfg.policy_version, "v1");
        assert!(!cfg.review_unknown);
        assert_eq!(cfg.repos.len(), 1);
        assert_eq!(cfg.repos[0].repo, "owner/demo");
        assert_eq!(cfg.repos[0].context_mode, ContextMode::DiffOnly);
        assert!(!cfg.repos[0].allow_fork_prs);
        assert!(cfg.reviewers.len() >= 4);
    }
}
