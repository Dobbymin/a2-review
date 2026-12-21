use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFamily {
    Claude,
    Gpt,
    Gemini,
    Custom(String),
}

impl ModelFamily {
    pub fn parse_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "claude" | "anthropic" => Self::Claude,
            "gpt" | "openai" | "codex" => Self::Gpt,
            "gemini" | "google" => Self::Gemini,
            other => Self::Custom(other.to_string()),
        }
    }
}

impl fmt::Display for ModelFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claude => write!(f, "claude"),
            Self::Gpt => write!(f, "gpt"),
            Self::Gemini => write!(f, "gemini"),
            Self::Custom(s) => write!(f, "{s}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Verdict {
    Pass,
    ChangesRequested,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pass => write!(f, "PASS"),
            Self::ChangesRequested => write!(f, "CHANGES_REQUESTED"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContextMode {
    #[default]
    DiffOnly,
    WorktreeReadonly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Running,
    Passed,
    ChangesRequested,
    Skipped,
    AuthRequired,
    QuotaExceeded,
    StaleHead,
    Failed,
    SameFamilyBlocked,
    DeterministicFailed,
    NeedsHuman,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GateStatus {
    Pass,
    Fail,
    #[default]
    Skipped,
}

impl fmt::Display for GateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Skipped => "SKIPPED",
        })
    }
}

/// Data-only reviewer input. Body, author, labels, comments, commit messages
/// and detected implementer are deliberately not representable here.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewInput {
    pub title: String,
    pub head_branch: String,
    pub base_branch: String,
    pub changed_files: Vec<String>,
    pub diff: String,
    pub check_results: ReviewChecks,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewChecks {
    pub status: GateStatus,
    /// Fixed check names/status only, never captured command output.
    pub checks: Vec<String>,
}

impl ReviewInput {
    pub fn new(
        pr: &PrInfo,
        diff: &str,
        check_results: GateStatus,
        strip_author_metadata: bool,
    ) -> Self {
        Self {
            title: if strip_author_metadata {
                crate::detect::redact_attribution(&pr.title)
            } else {
                pr.title.clone()
            },
            head_branch: pr.head_ref_name.clone(),
            base_branch: pr.base_ref_name.clone(),
            changed_files: pr.files.iter().map(|f| f.path.clone()).collect(),
            diff: diff.into(),
            check_results: ReviewChecks {
                status: check_results,
                checks: vec![],
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Critical,
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCategory {
    Correctness,
    Regression,
    Permissions,
    Boundary,
    Reliability,
    Maintainability,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewFinding {
    pub severity: FindingSeverity,
    pub category: FindingCategory,
    pub file_path: String,
    pub line_range: LineRange,
    pub evidence: String,
    pub repro_scenario: String,
    pub required_action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewVerdict {
    pub verdict: Verdict,
    pub findings: Vec<ReviewFinding>,
    pub checked_risks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrInfo {
    pub number: u64,
    #[serde(default)]
    pub author: Option<PrAuthor>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub is_cross_repository: Option<bool>,
    #[serde(default)]
    pub head_ref_oid: String,
    #[serde(default)]
    pub head_ref_name: String,
    #[serde(default)]
    pub base_ref_name: String,
    #[serde(default)]
    pub base_ref_oid: String,
    #[serde(default)]
    pub changed_files: Option<usize>,
    #[serde(default)]
    pub labels: Vec<PrLabel>,
    #[serde(default)]
    pub files: Vec<PrFile>,
    #[serde(default)]
    pub comments: Vec<PrComment>,
    #[serde(default)]
    pub commits: Vec<PrCommit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrLabel {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrFile {
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrComment {
    #[serde(default, rename = "viewerDidAuthor")]
    pub viewer_did_author: bool,
    #[serde(default, rename = "createdAt")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default, rename = "authorAssociation")]
    pub author_association: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub author: Option<PrAuthor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrAuthor {
    #[serde(default)]
    pub login: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrCommit {
    #[serde(default)]
    pub message_headline: String,
    #[serde(default)]
    pub message_body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImplDetection {
    pub families: BTreeSet<ModelFamily>,
    pub labels: Vec<String>,
    pub source: String,
}

impl ImplDetection {
    pub fn display_label(&self) -> String {
        if self.labels.is_empty() {
            self.families
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" + ")
        } else {
            self.labels.join(" + ")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewRecord {
    pub schema_version: u32,
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub policy_version: String,
    #[serde(default)]
    pub base_sha: String,
    pub impl_families: Vec<ModelFamily>,
    pub impl_label: String,
    pub reviewer_id: String,
    pub reviewer_family: Option<ModelFamily>,
    pub reviewer_model: String,
    pub status: ReviewStatus,
    #[serde(default)]
    pub deterministic_gate_status: GateStatus,
    #[serde(default)]
    pub round_number: usize,
    #[serde(default)]
    pub findings_count: usize,
    #[serde(default)]
    pub cross_family: bool,
    #[serde(default)]
    pub retry_count: u32,
    pub verdict: Option<Verdict>,
    pub message: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewActionReport {
    pub schema_version: u32,
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub status: ReviewStatus,
    #[serde(default)]
    pub deterministic_gate_status: GateStatus,
    #[serde(default)]
    pub round_number: usize,
    #[serde(default)]
    pub findings_count: usize,
    #[serde(default)]
    pub cross_family: bool,
    pub reviewer_id: Option<String>,
    pub verdict: Option<Verdict>,
    pub message: String,
    pub dry_run: bool,
}
