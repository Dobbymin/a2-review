use crate::model::{ContextMode, ModelFamily};
use crate::{A2ReviewError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, TableLike, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeterministicCheck {
    DiffWhitespace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerPair {
    pub implementer: ModelFamily,
    pub reviewer: ModelFamily,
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
    pub deterministic_checks: Vec<DeterministicCheck>,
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
    #[serde(default = "default_max_rereviews", alias = "max_review_rounds")]
    pub max_rereviews_per_pr: usize,
    #[serde(default = "default_true")]
    pub strip_author_metadata: bool,
    #[serde(default)]
    pub allowed_reviewer_pairs: Option<Vec<ReviewerPair>>,
    #[serde(default = "default_max_diff_chars")]
    pub max_diff_chars: usize,
    #[serde(default)]
    pub review_unknown: bool,
    #[serde(default)]
    pub model_aliases: BTreeMap<String, ModelFamily>,
    #[serde(default = "default_retry_cooldown_secs")]
    pub retry_cooldown_secs: u64,
    #[serde(default = "default_max_failure_retries")]
    pub max_failure_retries: u32,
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
fn default_retry_cooldown_secs() -> u64 {
    300
}
fn default_max_failure_retries() -> u32 {
    2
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

impl RepoConfig {
    pub fn validate_gate_config(&self) -> Result<()> {
        if self.deterministic_checks.is_empty() {
            return Ok(());
        }
        if self.context_mode != ContextMode::WorktreeReadonly
            || self.allow_fork_prs
            || !self.local_path.as_deref().is_some_and(Path::is_absolute)
            || !is_repo_slug(&self.repo)
        {
            return Err(A2ReviewError::Config(
                "deterministic_checks require worktree-readonly, a valid GitHub repository, an absolute local_path and allow_fork_prs = false".into(),
            ));
        }
        for (i, check) in self.deterministic_checks.iter().enumerate() {
            if self.deterministic_checks[..i].contains(check) {
                return Err(A2ReviewError::Config(
                    "duplicate deterministic check".into(),
                ));
            }
        }
        Ok(())
    }
}

// Implementer detection and verification use parse_str for family names.
// Configured custom identifiers must use the very same identity, not a
// differently-cased/spaced value or a built-in family disguised as Custom.
fn valid_reviewer_family(family: &ModelFamily) -> bool {
    match family {
        ModelFamily::Custom(id) => {
            !id.is_empty()
                && !id.chars().any(|c| c.is_whitespace() || c.is_control())
                && ModelFamily::parse_str(id) == *family
        }
        _ => true,
    }
}

impl Config {
    pub fn validate_reviewer_policies(&self) -> Result<()> {
        let mut reviewer_ids = std::collections::BTreeSet::new();
        if self.reviewers.iter().any(|reviewer| {
            !crate::detect::valid_reviewer_id(&reviewer.id)
                || !reviewer_ids.insert(reviewer.id.as_str())
        }) {
            return Err(A2ReviewError::Config(
                "reviewer IDs must be unique, non-empty ASCII letters, digits, or -_.".into(),
            ));
        }
        if self
            .reviewers
            .iter()
            .any(|r| !valid_reviewer_family(&r.family))
        {
            return Err(A2ReviewError::Config(
                "reviewer family must be built-in or a canonical custom identifier".into(),
            ));
        }
        if self
            .allowed_reviewer_pairs
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|pair| {
                !valid_reviewer_family(&pair.implementer)
                    || !valid_reviewer_family(&pair.reviewer)
                    || pair.implementer == pair.reviewer
            })
        {
            return Err(A2ReviewError::Config(
                "reviewer pairs must name two distinct valid families".into(),
            ));
        }
        if self.model_aliases.iter().any(|(alias, family)| {
            alias.trim().is_empty()
                || alias.chars().any(char::is_control)
                || !valid_reviewer_family(family)
        }) {
            return Err(A2ReviewError::Config(
                "model_aliases keys must be non-empty without control characters, and values must be valid families".into(),
            ));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).map_err(|e| file_error(path, "read", e))?;
        Self::parse(path, &raw)
    }

    pub fn load_optional(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(raw) => Self::parse(path, &raw).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(file_error(path, "read", e)),
        }
    }

    fn parse(path: &Path, raw: &str) -> Result<Self> {
        let mut cfg: Self = toml::from_str(raw).map_err(|e| file_error(path, "parse", e))?;
        cfg.validate_reviewer_policies()?;
        cfg.state_dir = expand_tilde(&cfg.state_dir);
        for repo in &mut cfg.repos {
            if let Some(p) = &repo.local_path {
                repo.local_path = Some(expand_tilde(p));
            }
        }
        for repo in &cfg.repos {
            repo.validate_gate_config()?;
        }
        Ok(cfg)
    }
}

const DEFAULT_CONFIG: &str = r#"# A2Review configuration (Auto to Review & AI to Review)
policy_version = "v1"
gh_bin = "gh"
poll_interval_secs = 60
max_rereviews_per_pr = 2
strip_author_metadata = true
max_diff_chars = 80000
review_unknown = false
state_dir = "~/.cache/a2review"

# Reviewers are matched by model family (NOT CLI binary name).
# Order defines priority when multiple cross-model reviewers are eligible.
# AGY is disabled by default. Its reviews run with every tool denied, and it
# is used only after `a2review doctor --smoke` has checked that the installed
# agy obeys those rules (re-run the check after updating agy).
[[reviewers]]
id = "agy-gemini"
adapter = "agy"
family = "gemini"
model = "gemini-4-neon-medium"
timeout_secs = 300
enabled = false

# Enable gemini-cli (set enabled = true) if you need Gemini-family reviews.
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
# family = { custom = "local-llama" }
# model = "qwen3-coder"
# bin = "my-cli"
# args_template = ["review", "--model", "{{model}}", "--prompt-file", "{{prompt_file}}"]
# timeout_secs = 300
# enabled = false

"#;

pub fn default_config_toml(repo: Option<&str>, local_path: Option<&str>) -> String {
    let repo_str = Value::from(repo.unwrap_or("owner/repo"));
    let local_line = match local_path {
        Some(p) => format!("local_path = {}", Value::from(p)),
        None => "# local_path = \"/path/to/local/checkout\" # required only for worktree-readonly"
            .to_string(),
    };
    format!(
        r#"{DEFAULT_CONFIG}[[repos]]
repo = {repo_str}
{local_line}
context_mode = "diff-only" # "diff-only" (safe default) or "worktree-readonly"
allowed_reviewers = []     # empty = allow all enabled cross-model reviewers
allow_fork_prs = false
# max_reviews_per_day = 30
enabled = true
"#
    )
}

/// A new repository, or explicit replacement settings for an existing repository.
pub struct NewRepo<'a> {
    pub repo: &'a str,
    pub context_mode: ContextMode,
    pub local_path: Option<&'a Path>,
}

pub fn is_repo_slug(slug: &str) -> bool {
    let Some((owner, name)) = slug.split_once('/') else {
        return false;
    };
    owner.starts_with(|c: char| c.is_ascii_alphanumeric())
        && owner.ends_with(|c: char| c.is_ascii_alphanumeric())
        // GitHub appends an underscore and a shortcode to Enterprise Managed User names.
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_slug(slug: &str) -> Result<()> {
    if !is_repo_slug(slug) {
        return Err(A2ReviewError::Config("expected GitHub owner/repo".into()));
    }
    Ok(())
}

impl NewRepo<'_> {
    fn validate(&self) -> Result<()> {
        validate_slug(self.repo)?;
        if self.context_mode == ContextMode::WorktreeReadonly && self.local_path.is_none() {
            return Err(A2ReviewError::Config(
                "worktree-readonly requires a local checkout path".into(),
            ));
        }
        if self.local_path.is_some_and(|p| {
            !p.to_str()
                .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0'))
        }) {
            return Err(A2ReviewError::Config(
                "local_path must be non-empty, valid UTF-8 and contain no NUL".into(),
            ));
        }
        if let Some(path) = self.local_path {
            let home_relative = path
                .strip_prefix("~")
                .is_ok_and(|relative| !relative.as_os_str().is_empty())
                && expand_tilde(path).is_absolute();
            if !path.is_absolute() && !home_relative {
                return Err(A2ReviewError::Config(
                    "local_path must be absolute or start with ~/ (for example ~/projects/repo)"
                        .into(),
                ));
            }
        }
        Ok(())
    }

    fn mode_name(&self) -> &'static str {
        match self.context_mode {
            ContextMode::DiffOnly => "diff-only",
            ContextMode::WorktreeReadonly => "worktree-readonly",
        }
    }
}

fn file_error(path: &Path, action: &str, error: impl std::fmt::Display) -> A2ReviewError {
    A2ReviewError::Config(format!("failed to {action} {}: {error}", path.display()))
}

// Lock a stable sidecar, not the config inode that is replaced by rename.
struct ConfigWriteLock(fs::File);

impl Drop for ConfigWriteLock {
    fn drop(&mut self) {
        // Do not unlink the sidecar: waiting writers may already have it open.
        let _ = self.0.unlock();
    }
}

fn config_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn canonical_config_path(path: &Path, create: bool) -> io::Result<PathBuf> {
    let mut target = path.to_path_buf();
    for _ in 0..40 {
        match target.canonicalize() {
            Ok(path) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let parent = config_parent(&target);
        match fs::read_link(&target) {
            // Canonicalize both an existing file and a dangling symlink to a
            // new file to the actual target, not the symlink itself.
            Ok(link) => target = parent.join(link),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
                ) =>
            {
                let name = target.file_name().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "expected a config filename")
                })?;
                if create {
                    fs::create_dir_all(parent)?;
                }
                return Ok(parent.canonicalize()?.join(name));
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "too many config symlinks",
    ))
}

struct ConfigWrite {
    path: PathBuf,
    original: Option<Vec<u8>>,
    _lock: ConfigWriteLock,
}

impl ConfigWrite {
    fn open(requested: &Path, create: bool) -> Result<Option<Self>> {
        let path = match canonical_config_path(requested, create) {
            Ok(path) => path,
            Err(e) if !create && e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(file_error(requested, "resolve config target", e)),
        };
        let name = path
            .file_name()
            .ok_or_else(|| file_error(&path, "lock config", "expected a config filename"))?;
        if name
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".a2review-edit.lock")
        {
            return Err(file_error(&path, "lock config", "reserved lock filename"));
        }
        let mut lock_name = std::ffi::OsString::from(".");
        lock_name.push(name);
        lock_name.push(".a2review-edit.lock");
        let lock_path = path.with_file_name(lock_name);
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| file_error(&lock_path, "open lock", e))?;
        file.lock().map_err(|e| file_error(&lock_path, "lock", e))?;
        let lock = ConfigWriteLock(file);

        // The target can appear while waiting for another writer. Re-resolve
        // under the lock before trusting the target or reading its contents.
        if canonical_config_path(requested, false)
            .map_err(|e| file_error(requested, "recheck config target", e))?
            != path
        {
            return Err(file_error(
                requested,
                "edit",
                "config target changed; retry",
            ));
        }
        let original = match fs::read(&path) {
            Ok(raw) => Some(raw),
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(file_error(&path, "read", e)),
        };
        Ok(Some(Self {
            path,
            original,
            _lock: lock,
        }))
    }

    fn required(path: &Path, create: bool) -> Result<Self> {
        Self::open(path, create)?
            .ok_or_else(|| file_error(path, "read", "configuration does not exist"))
    }

    fn persist(self, raw: &str) -> Result<()> {
        let path = &self.path;
        Config::parse(path, raw)?;
        let mut temp = tempfile::NamedTempFile::new_in(config_parent(path))
            .map_err(|e| file_error(path, "prepare update to", e))?;
        temp.write_all(raw.as_bytes())
            .map_err(|e| file_error(path, "write", e))?;
        if self.original.is_some() {
            let perms = fs::metadata(path)
                .map_err(|e| file_error(path, "stat", e))?
                .permissions();
            temp.as_file()
                .set_permissions(perms)
                .map_err(|e| file_error(path, "preserve permissions for", e))?;
        }
        temp.as_file()
            .sync_all()
            .map_err(|e| file_error(path, "sync update to", e))?;
        let committed = if let Some(original) = &self.original {
            // Best effort for external (non-locking) editors. Official writers
            // cannot change the file between this check and the rename.
            let current = fs::read(path).map_err(|e| file_error(path, "reread", e))?;
            if &current != original {
                return Err(A2ReviewError::Config(format!(
                    "{} changed while editing; retry with the latest configuration",
                    path.display()
                )));
            }
            temp.persist(path)
        } else {
            temp.persist_noclobber(path)
        };
        committed.map_err(|e| file_error(path, "save", e.error))?;
        Ok(())
    }
}

/// Write the init template using the same transaction as repository edits.
pub fn init_config(
    path: &Path,
    repo: Option<&str>,
    local_path: Option<&str>,
    force: bool,
) -> Result<()> {
    let file = ConfigWrite::required(path, true)?;
    if file.original.is_some() && !force {
        return Err(A2ReviewError::Config(format!(
            "{} already exists (pass --force to overwrite)",
            path.display()
        )));
    }
    file.persist(&default_config_toml(repo, local_path))
}

struct ConfigEdit {
    file: ConfigWrite,
    doc: DocumentMut,
}

impl ConfigEdit {
    fn open(path: &Path, create: bool) -> Result<Option<Self>> {
        let Some(file) = ConfigWrite::open(path, create)? else {
            return Ok(None);
        };
        let raw = if let Some(bytes) = &file.original {
            std::str::from_utf8(bytes).map_err(|e| file_error(&file.path, "read", e))?
        } else {
            DEFAULT_CONFIG
        };
        Config::parse(&file.path, raw)?;
        let doc = raw
            .parse()
            .map_err(|e| file_error(&file.path, "parse", e))?;
        Ok(Some(Self { file, doc }))
    }

    fn required(path: &Path, create: bool) -> Result<Self> {
        Self::open(path, create)?
            .ok_or_else(|| file_error(path, "read", "configuration does not exist"))
    }

    fn repos(&mut self) -> Result<RepoTables<'_>> {
        let table = self.doc.as_table_mut();
        if !table.contains_key("repos") {
            table.insert("repos", Item::ArrayOfTables(ArrayOfTables::new()));
        }
        self.tables("repos")
    }

    fn tables(&mut self, key: &str) -> Result<RepoTables<'_>> {
        match self.doc.get_mut(key) {
            Some(Item::ArrayOfTables(tables)) => Ok(RepoTables::Tables(tables)),
            Some(Item::Value(Value::Array(tables))) => Ok(RepoTables::Inline(tables)),
            _ => Err(A2ReviewError::Config(format!(
                "{key} must be an array of tables"
            ))),
        }
    }

    fn persist(self) -> Result<()> {
        let mut raw = self.doc.to_string();
        if let Some(original) = &self.file.original {
            // toml_edit emits LF separators. Match a consistently CRLF source,
            // and do not introduce a final newline if the source had none.
            if original.windows(2).any(|pair| pair == b"\r\n")
                && original
                    .windows(2)
                    .all(|pair| pair[1] != b'\n' || pair[0] == b'\r')
                && !original.starts_with(b"\n")
            {
                raw = raw.replace("\r\n", "\n").replace('\n', "\r\n");
            }
            if !original.ends_with(b"\n") && raw.ends_with('\n') {
                raw.pop();
                if raw.ends_with('\r') {
                    raw.pop();
                }
            }
        }
        self.file.persist(&raw)
    }
}

/// Support the recommended [[repos]] shape and valid inline TOML arrays without converting
/// either representation (including an explicitly empty, commented array).
enum RepoTables<'a> {
    Tables(&'a mut ArrayOfTables),
    Inline(&'a mut Array),
}

impl RepoTables<'_> {
    fn matches(&self, index: usize, slug: &str) -> bool {
        let current = match self {
            Self::Tables(tables) => tables
                .get(index)
                .and_then(|table| table.get("repo"))
                .and_then(Item::as_str),
            Self::Inline(tables) => tables
                .get(index)
                .and_then(Value::as_inline_table)
                .and_then(|table| table.get("repo"))
                .and_then(Value::as_str),
        };
        current.is_some_and(|repo| repo.eq_ignore_ascii_case(slug))
    }

    fn len(&self) -> usize {
        match self {
            Self::Tables(tables) => tables.len(),
            Self::Inline(tables) => tables.len(),
        }
    }

    fn find_unique(&self, slug: &str) -> Result<Option<usize>> {
        let mut indices = (0..self.len()).filter(|&i| self.matches(i, slug));
        match (indices.next(), indices.next()) {
            (Some(index), None) => Ok(Some(index)),
            (None, _) => Ok(None),
            _ => Err(A2ReviewError::Config(format!(
                "repository {slug} is configured more than once; resolve duplicates in config.toml"
            ))),
        }
    }

    fn push(&mut self, table: Table) {
        match self {
            Self::Tables(tables) => tables.push(table),
            Self::Inline(tables) => tables.push(table.into_inline_table()),
        }
    }

    fn remove(&mut self, index: usize) {
        match self {
            Self::Tables(tables) => tables.remove(index),
            Self::Inline(tables) => {
                tables.remove(index);
            }
        }
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut dyn TableLike> {
        match self {
            Self::Tables(tables) => tables
                .get_mut(index)
                .map(|table| table as &mut dyn TableLike),
            Self::Inline(tables) => tables
                .get_mut(index)
                .and_then(Value::as_inline_table_mut)
                .map(|table| table as &mut dyn TableLike),
        }
    }
}

fn set_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(current) = table.get_mut(key).and_then(Item::as_value_mut) {
        *value.decor_mut() = current.decor().clone();
        *current = value;
    } else {
        table.insert(key, Item::Value(value));
    }
}

/// Adds unique repositories in a single write. An empty selection does not create a config.
pub fn add_repos(path: &Path, repos: &[NewRepo<'_>]) -> Result<usize> {
    if repos.is_empty() {
        return Ok(0);
    }
    for repo in repos {
        repo.validate()?;
    }
    let mut edit = ConfigEdit::required(path, true)?;
    let mut tables = edit.repos()?;
    let mut added = 0;
    for repo in repos {
        if (0..tables.len()).any(|index| tables.matches(index, repo.repo)) {
            continue;
        }
        let mut table = Table::new();
        table.insert("repo", toml_edit::value(repo.repo));
        table.insert("enabled", toml_edit::value(true));
        table.insert("context_mode", toml_edit::value(repo.mode_name()));
        if let Some(local_path) = repo.local_path {
            table.insert(
                "local_path",
                toml_edit::value(local_path.to_string_lossy().as_ref()),
            );
        }
        tables.push(table);
        added += 1;
    }
    if added != 0 {
        edit.persist()?;
    }
    Ok(added)
}

pub fn remove_repo(path: &Path, slug: &str) -> Result<bool> {
    validate_slug(slug)?;
    let Some(mut edit) = ConfigEdit::open(path, false)? else {
        return Ok(false);
    };
    let mut tables = edit.repos()?;
    let Some(index) = tables.find_unique(slug)? else {
        return Ok(false);
    };
    tables.remove(index);
    edit.persist()?;
    Ok(true)
}

fn update_repo(
    path: &Path,
    slug: &str,
    update: impl FnOnce(&mut dyn TableLike) -> bool,
) -> Result<bool> {
    validate_slug(slug)?;
    let mut edit = ConfigEdit::required(path, false)?;
    let mut tables = edit.repos()?;
    let index = tables
        .find_unique(slug)?
        .ok_or_else(|| A2ReviewError::Config(format!("repository {slug} not found")))?;
    let table = tables
        .get_mut(index)
        .ok_or_else(|| A2ReviewError::Config("repository must be a table".into()))?;
    if !update(table) {
        return Ok(false);
    }
    edit.persist()?;
    Ok(true)
}

pub fn set_repo_enabled(path: &Path, slug: &str, enabled: bool) -> Result<bool> {
    update_repo(path, slug, |table| set_enabled(table, enabled))
}

fn set_enabled(table: &mut dyn TableLike, enabled: bool) -> bool {
    if table.get("enabled").and_then(Item::as_bool).unwrap_or(true) == enabled {
        return false;
    }
    set_value(table, "enabled", Value::from(enabled));
    true
}

/// Reviewer ids are unique and case-sensitive; loading the config checks that.
pub fn set_reviewer_enabled(path: &Path, id: &str, enabled: bool) -> Result<bool> {
    let mut edit = ConfigEdit::required(path, false)?;
    let mut tables = edit.tables("reviewers")?;
    for index in 0..tables.len() {
        if let Some(table) = tables.get_mut(index)
            && table.get("id").and_then(Item::as_str) == Some(id)
        {
            let changed = set_enabled(table, enabled);
            if changed {
                edit.persist()?;
            }
            return Ok(changed);
        }
    }
    Err(A2ReviewError::Config(format!("reviewer {id} not found")))
}

/// Switches context mode, keeping a configured local path unless a replacement is given.
pub fn set_repo_context(path: &Path, settings: NewRepo<'_>) -> Result<bool> {
    settings.validate()?;
    update_repo(path, settings.repo, |table| {
        let new_mode = settings.mode_name();
        let old_mode = table
            .get("context_mode")
            .and_then(Item::as_str)
            .unwrap_or("diff-only");
        let changed_mode = new_mode != old_mode;
        if changed_mode {
            set_value(table, "context_mode", Value::from(new_mode));
        }
        let mut changed_path = false;
        if let Some(local_path) = settings.local_path {
            let same_path =
                table
                    .get("local_path")
                    .and_then(Item::as_str)
                    .is_some_and(|old_path| {
                        expand_tilde(Path::new(old_path)) == expand_tilde(local_path)
                    });
            if !same_path {
                set_value(
                    table,
                    "local_path",
                    Value::from(local_path.to_string_lossy().as_ref()),
                );
                changed_path = true;
            }
        }
        changed_mode || changed_path
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_ids_are_safe_and_unique() {
        let path = Path::new("fixture.toml");
        let mut cfg = Config::parse(path, &default_config_toml(None, None)).unwrap();
        let valid_id = cfg.reviewers[0].id.clone();
        for invalid in ["", "wrong id", "id/other", "id:other", "reviewer\nresult"] {
            cfg.reviewers[0].id = invalid.into();
            assert!(cfg.validate_reviewer_policies().is_err());
        }
        cfg.reviewers[0].id = valid_id;
        cfg.reviewers[1].id = cfg.reviewers[0].id.clone();
        assert!(cfg.validate_reviewer_policies().is_err());
        cfg.reviewers[1].id = "reviewer-2_b.v1".into();
        assert!(cfg.validate_reviewer_policies().is_ok());
    }

    #[test]
    fn custom_reviewer_families_cannot_alias_builtins_or_noncanonical_ids() {
        let path = Path::new("fixture.toml");
        for alias in [
            "claude",
            "anthropic",
            "gpt",
            "openai",
            "codex",
            "gemini",
            "google",
            " CLAUDE ",
            "Local-Model",
            "",
            "local model",
            "local\tmodel",
            "local\0model",
        ] {
            let family = ModelFamily::Custom(alias.into());
            assert!(!valid_reviewer_family(&family));
            let mut cfg = Config::parse(path, &default_config_toml(None, None)).unwrap();
            cfg.reviewers[0].family = family.clone();
            assert!(cfg.validate_reviewer_policies().is_err());
            cfg.reviewers[0].family = ModelFamily::Gemini;
            for (implementer, reviewer) in [
                (family.clone(), ModelFamily::Gpt),
                (ModelFamily::Gpt, family),
            ] {
                cfg.allowed_reviewer_pairs = Some(vec![ReviewerPair {
                    implementer,
                    reviewer,
                }]);
                assert!(cfg.validate_reviewer_policies().is_err());
            }
        }
        let valid = r#"
allowed_reviewer_pairs = [{ implementer = "gpt", reviewer = { custom = "local-llama.v2" } }]
[[reviewers]]
id = "local"
adapter = "custom"
family = { custom = "local-llama.v2" }
model = "fixture"
"#;
        assert!(Config::parse(path, valid).is_ok());
        assert!(Config::parse(path, &valid.replace("local-llama.v2", "openai")).is_err());
        assert!(
            Config::parse(
                path,
                r#"allowed_reviewer_pairs = [{ implementer = "gpt", reviewer = "gpt" }]"#
            )
            .is_err()
        );
    }

    #[test]
    fn deterministic_checks_config_is_opt_in_and_fail_closed() {
        let raw = r#"
max_review_rounds = 3
allowed_reviewer_pairs = [{ implementer = "claude", reviewer = "gpt" }]
[[repos]]
repo = "owner/repo"
local_path = "~/review-checkout"
context_mode = "worktree-readonly"
deterministic_checks = ["diff-whitespace"]
"#;
        let path = Path::new("fixture.toml");
        let cfg = Config::parse(path, raw).unwrap();
        assert_eq!(cfg.max_rereviews_per_pr, 3);
        assert!(cfg.strip_author_metadata);
        assert_eq!(
            cfg.allowed_reviewer_pairs.unwrap()[0].reviewer,
            ModelFamily::Gpt
        );
        assert_eq!(
            cfg.repos[0].deterministic_checks,
            [DeterministicCheck::DiffWhitespace]
        );
        for invalid in [
            raw.replace("worktree-readonly", "diff-only"),
            raw.replace("diff-whitespace", "unknown-check"),
            raw.replace("~/review-checkout", "relative/path"),
            raw.replace(
                "[\"diff-whitespace\"]",
                "[\"diff-whitespace\", \"diff-whitespace\"]",
            ),
            format!("{raw}allow_fork_prs = true"),
        ] {
            assert!(
                Config::parse(path, &invalid).is_err(),
                "invalid fixture accepted"
            );
        }
    }

    #[test]
    fn default_config_toml_parses_cleanly() {
        let raw = default_config_toml(Some("owner/demo"), None);
        assert!(raw.contains("{{prompt_file}}"));
        let cfg: Config = toml::from_str(&raw).expect("default config must parse");
        assert_eq!(cfg.policy_version, "v1");
        assert!(!cfg.review_unknown);
        assert_eq!(cfg.repos.len(), 1);
        assert_eq!(cfg.repos[0].repo, "owner/demo");
        assert_eq!(cfg.repos[0].context_mode, ContextMode::DiffOnly);
        assert!(!cfg.repos[0].allow_fork_prs);
        assert!(cfg.reviewers.len() >= 4);
    }

    fn diff_only(repo: &str) -> NewRepo<'_> {
        NewRepo {
            repo,
            context_mode: ContextMode::DiffOnly,
            local_path: None,
        }
    }

    #[test]
    fn starter_escapes_toml_values() {
        let local = r#"~/checkouts/quote"slash\"#;
        let cfg: Config =
            toml::from_str(&default_config_toml(Some("owner/demo"), Some(local))).unwrap();
        assert_eq!(cfg.repos[0].local_path.as_deref(), Some(Path::new(local)));
    }

    #[test]
    fn onboarding_adds_only_selected_repositories_and_does_not_overwrite_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        assert!(Config::load_optional(&path).unwrap().is_none());
        assert_eq!(add_repos(&path, &[]).unwrap(), 0);
        assert!(
            add_repos(
                &path,
                &[diff_only("valid/repo"), diff_only("https://untrusted")]
            )
            .is_err()
        );
        assert!(!path.exists());
        assert_eq!(
            add_repos(
                &path,
                &[
                    diff_only("Owner/One"),
                    diff_only("Org/Two"),
                    diff_only("OWNER/one")
                ],
            )
            .unwrap(),
            2
        );
        let original = fs::read_to_string(&path).unwrap();
        assert!(original.contains("# A2Review configuration"));
        assert_eq!(add_repos(&path, &[diff_only("org/two")]).unwrap(), 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let cfg = Config::load(&path).unwrap();
        let slugs: Vec<_> = cfg.repos.iter().map(|repo| repo.repo.as_str()).collect();
        assert_eq!(slugs, ["Owner/One", "Org/Two"]);
        assert!(cfg.repos.iter().all(|repo| {
            repo.enabled && !repo.allow_fork_prs && repo.context_mode == ContextMode::DiffOnly
        }));
        assert!(cfg.reviewers.len() >= 4);
    }

    #[test]
    fn mutations_preserve_existing_comments_layout_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = r#"# policy note
poll_interval_secs   = 91
custom_setting = 'do not touch' # unknown field

# Repo A note
[[repos]]  # A
repo  = 'Org/One' # repo
enabled  = true  # toggle note
context_mode = 'diff-only' # mode note
local_path = '/tmp/old' # path note

# Repo B note
[[repos]]  # B
repo = 'Org/Two'

# eof note
"#;
        fs::write(&path, original).unwrap();
        assert!(set_repo_enabled(&path, "org/one", false).unwrap());
        let disabled = original.replace("enabled  = true ", "enabled  = false ");
        assert_eq!(fs::read_to_string(&path).unwrap(), disabled);
        assert!(!set_repo_enabled(&path, "ORG/ONE", false).unwrap());
        assert!(!set_repo_enabled(&path, "ORG/TWO", true).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), disabled);
        let checkout = Path::new(r#"/tmp/checkout "two""#);
        let settings = NewRepo {
            repo: "org/one",
            context_mode: ContextMode::WorktreeReadonly,
            local_path: Some(checkout),
        };
        assert!(set_repo_context(&path, settings).unwrap());
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("context_mode = \"worktree-readonly\" # mode note"));
        let rendered_path = Value::from(checkout.to_str().unwrap());
        assert!(raw.contains(&format!("local_path = {rendered_path} # path note")));
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.repos[0].context_mode, ContextMode::WorktreeReadonly);
        assert_eq!(cfg.repos[0].local_path.as_deref(), Some(checkout));
        assert!(set_repo_context(&path, diff_only("Org/One")).unwrap());
        assert_eq!(
            Config::load(&path).unwrap().repos[0].local_path.as_deref(),
            Some(checkout)
        );
        assert!(remove_repo(&path, "ORG/ONE").unwrap());
        let raw = fs::read_to_string(&path).unwrap();
        let expected = original.lines().take(4).collect::<Vec<_>>().join("\n");
        assert!(raw.starts_with(&expected));
        assert!(raw.contains("# Repo B note\n[[repos]]  # B\nrepo = 'Org/Two'"));
        assert!(raw.ends_with("# eof note\n"));
        assert!(remove_repo(&path, "Org/Two").unwrap());
        assert!(Config::load(&path).unwrap().repos.is_empty());
    }

    #[test]
    fn reviewer_switch_changes_only_its_own_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let profile = "adapter = 'custom'\nfamily = 'gpt'\nmodel = 'm'\n";
        let original = format!(
            "# note\n[[reviewers]] # first\nid = 'a'\n{profile}enabled = true # why\n\n[[reviewers]]\nid = 'b'\n{profile}"
        );
        fs::write(&path, &original).unwrap();
        assert!(set_reviewer_enabled(&path, "a", false).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replace("enabled = true", "enabled = false")
        );
        assert!(!set_reviewer_enabled(&path, "b", true).unwrap());
        assert!(set_reviewer_enabled(&path, "b", false).unwrap());
        let reviewers = Config::load(&path).unwrap().reviewers;
        assert!(reviewers.iter().all(|r| !r.enabled));
        assert!(set_reviewer_enabled(&path, "A", true).is_err());
    }

    #[test]
    fn edits_valid_inline_arrays_and_preserves_outer_comment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "repos = [] # inline note\n").unwrap();
        assert_eq!(add_repos(&path, &[diff_only("owner/name")]).unwrap(), 1);
        assert!(set_repo_enabled(&path, "owner/name", false).unwrap());
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.starts_with("repos = [{"));
        assert!(raw.ends_with("] # inline note\n"));
        assert!(!Config::load(&path).unwrap().repos[0].enabled);
        assert!(remove_repo(&path, "owner/name").unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "repos = [] # inline note\n"
        );
    }

    #[test]
    fn invalid_or_ambiguous_existing_config_is_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for broken in ["repos = [", "poll_interval_secs = 'not a number'"] {
            fs::write(&path, broken).unwrap();
            assert!(Config::load_optional(&path).is_err());
            assert!(add_repos(&path, &[diff_only("owner/name")]).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        }
        let duplicate = "[[repos]]\nrepo = 'Owner/Name'\n[[repos]]\nrepo = 'owner/name'\n";
        fs::write(&path, duplicate).unwrap();
        assert!(set_repo_enabled(&path, "owner/name", false).is_err());
        assert!(!remove_repo(&path, "owner/missing").unwrap());
        assert!(remove_repo(&path, "owner/name").is_err());
        assert!(
            set_repo_context(
                &path,
                NewRepo {
                    repo: "owner/name",
                    context_mode: ContextMode::WorktreeReadonly,
                    local_path: None
                }
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), duplicate);
    }

    #[test]
    fn official_edits_serialize_and_keep_a_parallel_disable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        init_config(&path, Some("owner/first"), None, false).unwrap();

        let mut edit = ConfigEdit::required(&path, false).unwrap();
        let mut tables = edit.repos().unwrap();
        set_value(tables.get_mut(0).unwrap(), "enabled", Value::from(false));

        // A second open file description can see that the stable sidecar is
        // held while the first writer still owns a previously read snapshot.
        let lock_path = dir.path().join(".config.toml.a2review-edit.lock");
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
        std::thread::scope(|scope| {
            let (starting, ready) = std::sync::mpsc::channel();
            let path = &path;
            let worker = scope.spawn(move || {
                starting.send(()).unwrap();
                add_repos(path, &[diff_only("owner/second")]).unwrap()
            });
            ready.recv().unwrap();
            edit.persist().unwrap();
            assert_eq!(worker.join().unwrap(), 1);
        });

        let cfg = Config::load(&path).unwrap();
        assert!(!cfg.repos[0].enabled);
        assert_eq!(cfg.repos[1].repo, "owner/second");
        assert!(lock_path.exists());
        lock.try_lock().unwrap();
        lock.unlock().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_new_target_share_the_same_stable_lock() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("target/config.toml");
        let alias = dir.path().join("dotfiles/config-link.toml");
        let alias_parent = alias.parent().unwrap();
        fs::create_dir(alias_parent).unwrap();
        std::os::unix::fs::symlink("../target/config.toml", &alias).unwrap();

        let edit = ConfigEdit::required(&alias, true).unwrap();
        assert_eq!(
            edit.file.path,
            destination
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap()
                .join("config.toml")
        );
        let lock_path = destination.with_file_name(".config.toml.a2review-edit.lock");
        let lock = fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
        edit.persist().unwrap();

        add_repos(&alias, &[diff_only("owner/second")]).unwrap();
        assert!(fs::symlink_metadata(&alias).unwrap().is_symlink());
        assert!(
            !alias
                .with_file_name(".config-link.toml.a2review-edit.lock")
                .exists()
        );
        assert_eq!(
            Config::load(&destination).unwrap().repos[0].repo,
            "owner/second"
        );
    }

    #[test]
    fn remove_missing_repo_is_a_noop_and_init_overwrites_only_with_force() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        assert!(!remove_repo(&path, "owner/missing").unwrap());
        assert!(!path.exists());
        init_config(&path, Some("owner/first"), None, false).unwrap();
        let initial = fs::read(&path).unwrap();
        assert!(!remove_repo(&path, "owner/missing").unwrap());
        assert!(init_config(&path, Some("owner/second"), None, false).is_err());
        assert_eq!(fs::read(&path).unwrap(), initial);
        fs::write(&path, [0xff]).unwrap();
        init_config(&path, Some("owner/second"), None, true).unwrap();
        assert_eq!(Config::load(&path).unwrap().repos[0].repo, "owner/second");
    }

    #[test]
    fn save_refuses_config_created_or_changed_by_another_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let edit = ConfigEdit::required(&path, true).unwrap();
        let recent = "# externally edited\n";
        fs::write(&path, recent).unwrap();
        assert!(edit.persist().is_err());
        let edit = ConfigEdit::required(&path, false).unwrap();
        let newer = "# more recent\n";
        fs::write(&path, newer).unwrap();
        assert!(edit.persist().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn edit_preserves_crlf_and_absent_final_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "# start\r\n[[repos]]\r\nrepo = 'o/r'\r\nenabled = true # keep";
        fs::write(&path, original).unwrap();
        assert!(set_repo_enabled(&path, "o/r", false).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replace("true", "false")
        );
    }

    #[test]
    fn keeping_expanded_checkout_does_not_rewrite_tilde() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "[[repos]]\nrepo = 'owner/name'\nlocal_path = '~/checkout' # keep\n";
        fs::write(&path, original).unwrap();
        let config = Config::load(&path).unwrap();
        let settings = NewRepo {
            repo: "owner/name",
            context_mode: ContextMode::WorktreeReadonly,
            local_path: config.repos[0].local_path.as_deref(),
        };
        assert!(set_repo_context(&path, settings).unwrap());
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("local_path = '~/checkout' # keep")
        );
    }

    #[test]
    fn new_checkout_paths_must_not_depend_on_the_current_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for invalid in ["repo", "./repo", "../repo", "~", "~/", "~another/repo"] {
            let error = add_repos(
                &path,
                &[NewRepo {
                    repo: "owner/name",
                    context_mode: ContextMode::WorktreeReadonly,
                    local_path: Some(Path::new(invalid)),
                }],
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("must be absolute or start with ~/")
            );
            assert!(!path.exists());
        }
        let checkout = dir.path().join("checkouts/repo");
        assert_eq!(
            add_repos(
                &path,
                &[NewRepo {
                    repo: "owner/name",
                    context_mode: ContextMode::WorktreeReadonly,
                    local_path: Some(&checkout),
                }],
            )
            .unwrap(),
            1
        );
        assert_eq!(
            Config::load(&path).unwrap().repos[0].local_path.as_deref(),
            Some(checkout.as_path())
        );
        let before = fs::read_to_string(&path).unwrap();
        assert!(
            set_repo_context(
                &path,
                NewRepo {
                    repo: "owner/name",
                    context_mode: ContextMode::WorktreeReadonly,
                    local_path: Some(Path::new("../other")),
                },
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        if home_dir().is_absolute() {
            assert!(
                set_repo_context(
                    &path,
                    NewRepo {
                        repo: "owner/name",
                        context_mode: ContextMode::WorktreeReadonly,
                        local_path: Some(Path::new("~/checkouts/repo")),
                    },
                )
                .unwrap()
            );
            assert_eq!(
                Config::load(&path).unwrap().repos[0].local_path,
                Some(home_dir().join("checkouts/repo"))
            );
        }
    }

    #[test]
    fn legacy_relative_checkout_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let existing = "[[repos]]\nrepo = 'owner/name'\ncontext_mode = 'worktree-readonly'\nlocal_path = 'relative/repo'\n";
        fs::write(&path, existing).unwrap();
        assert_eq!(
            Config::load(&path).unwrap().repos[0].local_path,
            Some(PathBuf::from("relative/repo"))
        );
        assert!(set_repo_enabled(&path, "owner/name", false).unwrap());
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("local_path = 'relative/repo'")
        );
    }

    #[test]
    fn slug_requires_a_single_owner_and_safe_repository_segment() {
        for slug in [
            "Dobby-42/repo.name-v2_foo",
            "mona-cat_octo/repo",
            "octo_admin/repo",
            "o/.github",
            "o/_",
        ] {
            assert!(is_repo_slug(slug), "{slug}");
        }
        for slug in [
            "",
            "/r",
            "o/",
            "-o/r",
            "o-/r",
            "_o/r",
            "o_/r",
            "o\n_n/r",
            "o/r/s",
            "o/.",
            "o/..",
            "o/r?param",
            "o/r\n",
            "o/r:r",
            "o/привет",
        ] {
            assert!(!is_repo_slug(slug), "{slug:?}");
        }
    }
}
