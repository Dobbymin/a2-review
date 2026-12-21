use crate::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const EVENTS_FILE: &str = "events.jsonl";
pub const EVENTS_ROTATED_FILE: &str = "events.jsonl.1";
pub const MAX_EVENTS_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    ReviewStarted,
    ReviewPosted,
    ReviewFailed,
    ReviewerFallback,
    ReviewSkipped,
    NeedsHuman,
    PollError,
    LockBusy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEntry {
    pub timestamp: DateTime<Utc>,
    pub kind: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

impl EventEntry {
    pub fn new(kind: EventKind, message: impl Into<String>) -> Self {
        Self {
            timestamp: Utc::now(),
            kind,
            repo: None,
            pr_number: None,
            head_sha: None,
            reviewer_id: None,
            reason_code: None,
            message: message.into(),
            diagnostic: None,
        }
    }

    pub fn is_error_or_missing_review(&self) -> bool {
        match self.kind {
            EventKind::ReviewFailed
            | EventKind::NeedsHuman
            | EventKind::PollError
            | EventKind::LockBusy => true,
            EventKind::ReviewSkipped => matches!(
                self.reason_code.as_deref(),
                Some(
                    "impl_unknown" | "same_family" | "no_eligible" | "daily_cap" | "retry_cooldown"
                )
            ),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct EventFilter {
    pub errors_only: bool,
    pub repo: Option<String>,
    pub pr_number: Option<u64>,
    pub limit: usize,
}

fn events_path(state_dir: &Path) -> PathBuf {
    state_dir.join(EVENTS_FILE)
}

fn rotate_if_needed(path: &Path, max_bytes: u64) -> Result<()> {
    if let Ok(meta) = fs::metadata(path)
        && meta.len() > max_bytes
        && let Some(parent) = path.parent()
    {
        let rotated = parent.join(EVENTS_ROTATED_FILE);
        fs::rename(path, rotated)?;
    }
    Ok(())
}

pub fn append_event(state_dir: &Path, entry: &EventEntry) -> Result<()> {
    append_event_with_limit(state_dir, entry, MAX_EVENTS_BYTES)
}

pub fn append_event_with_limit(state_dir: &Path, entry: &EventEntry, max_bytes: u64) -> Result<()> {
    fs::create_dir_all(state_dir)?;
    let path = events_path(state_dir);
    rotate_if_needed(&path, max_bytes)?;
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    file.write_all(&line)?;
    Ok(())
}

pub fn read_events(state_dir: &Path, filter: &EventFilter) -> Result<Vec<EventEntry>> {
    let mut out = Vec::new();
    for file in [state_dir.join(EVENTS_ROTATED_FILE), events_path(state_dir)] {
        if !file.exists() {
            continue;
        }
        let raw = fs::read_to_string(&file)?;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<EventEntry>(trimmed) else {
                continue;
            };
            if filter.errors_only && !entry.is_error_or_missing_review() {
                continue;
            }
            if let Some(repo) = &filter.repo
                && !entry
                    .repo
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(repo))
            {
                continue;
            }
            if let Some(pr) = filter.pr_number
                && entry.pr_number != Some(pr)
            {
                continue;
            }
            out.push(entry);
        }
    }
    let limit = if filter.limit == 0 { 50 } else { filter.limit };
    if out.len() > limit {
        let start = out.len() - limit;
        out.drain(..start);
    }
    out.reverse();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_rotates_skips_corrupt_lines_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let mut started = EventEntry::new(EventKind::ReviewStarted, "started");
        started.repo = Some("owner/demo".into());
        started.pr_number = Some(1);
        append_event_with_limit(dir.path(), &started, 500).unwrap();

        let mut skipped = EventEntry::new(EventKind::ReviewSkipped, "impl unknown");
        skipped.repo = Some("owner/demo".into());
        skipped.pr_number = Some(2);
        skipped.reason_code = Some("impl_unknown".into());
        append_event_with_limit(dir.path(), &skipped, 500).unwrap();

        let mut draft = EventEntry::new(EventKind::ReviewSkipped, "draft");
        draft.repo = Some("owner/other".into());
        draft.pr_number = Some(3);
        draft.reason_code = Some("draft".into());
        append_event_with_limit(dir.path(), &draft, 500).unwrap();

        let mut fail = EventEntry::new(EventKind::ReviewFailed, "exit 2");
        fail.repo = Some("owner/demo".into());
        fail.pr_number = Some(2);
        fail.diagnostic = Some("bad arg".into());
        append_event_with_limit(dir.path(), &fail, 100).unwrap();

        // Corrupt line should be ignored
        let mut f = OpenOptions::new()
            .append(true)
            .open(events_path(dir.path()))
            .unwrap();
        writeln!(f, "{{not json").unwrap();

        let all = read_events(
            dir.path(),
            &EventFilter {
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].kind, EventKind::ReviewFailed);

        let errs = read_events(
            dir.path(),
            &EventFilter {
                errors_only: true,
                repo: Some("owner/demo".into()),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(errs.len(), 2);
        assert!(errs.iter().any(|e| e.kind == EventKind::ReviewFailed));
        assert!(
            errs.iter()
                .any(|e| e.reason_code.as_deref() == Some("impl_unknown"))
        );
        assert!(dir.path().join(EVENTS_ROTATED_FILE).exists());
    }
}
