use crate::model::{ReviewRecord, SCHEMA_VERSION};
use crate::{A2ReviewError, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateData {
    pub schema_version: u32,
    #[serde(default)]
    pub records: BTreeMap<String, ReviewRecord>,
    #[serde(default)]
    pub notified: BTreeMap<String, String>,
    #[serde(default)]
    pub daily_counts: BTreeMap<String, u32>,
    #[serde(default)]
    pub daily_invocations: BTreeMap<String, u32>,
    #[serde(default)]
    pub last_skip_reasons: BTreeMap<String, String>,
}

impl Default for StateData {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            records: BTreeMap::new(),
            notified: BTreeMap::new(),
            daily_counts: BTreeMap::new(),
            daily_invocations: BTreeMap::new(),
            last_skip_reasons: BTreeMap::new(),
        }
    }
}

pub struct ProcessLock {
    file: File,
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        // End this tick's lock even if a child is between fork and exec and
        // temporarily holds a duplicate descriptor. Closing alone can defer it.
        let _ = self.file.unlock();
    }
}

impl ProcessLock {
    pub fn try_acquire(lock_path: &Path) -> Result<Option<Self>> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(A2ReviewError::Io(e)),
        }
    }
}

pub struct StateStore {
    path: PathBuf,
    pub data: StateData,
}

impl StateStore {
    pub fn load(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let path = state_dir.join("state.json");
        let data = if path.exists() {
            let raw = fs::read_to_string(&path)?;
            {
                let parsed: StateData = serde_json::from_str(&raw)?;
                if parsed.schema_version != SCHEMA_VERSION {
                    return Err(A2ReviewError::Config(
                        "Unsupported state schema; refusing to discard review history".into(),
                    ));
                }
                parsed
            }
        } else {
            StateData::default()
        };
        Ok(Self { path, data })
    }

    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let parent = self.path.parent().expect("state path has a directory");
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut tmp, &self.data)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path).map_err(|err| err.error)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub fn record_key(repo: &str, pr_number: u64, head_sha: &str, policy_version: &str) -> String {
        format!(
            "{repo}#{pr_number}@{}::{policy_version}",
            head_sha.to_lowercase()
        )
    }

    pub fn daily_key(repo: &str) -> String {
        format!("{repo}::{}", Utc::now().format("%Y-%m-%d"))
    }

    pub fn today_count(&self, repo: &str) -> u32 {
        *self
            .data
            .daily_counts
            .get(&Self::daily_key(repo))
            .unwrap_or(&0)
    }

    pub fn increment_today(&mut self, repo: &str) {
        let key = Self::daily_key(repo);
        *self.data.daily_counts.entry(key).or_insert(0) += 1;
    }

    pub fn today_invocations(&self, repo: &str) -> u32 {
        *self
            .data
            .daily_invocations
            .get(&Self::daily_key(repo))
            .unwrap_or(&0)
    }

    pub fn increment_today_invocations(&mut self, repo: &str) {
        let key = Self::daily_key(repo);
        *self.data.daily_invocations.entry(key).or_insert(0) += 1;
    }

    pub fn skip_reason_key(repo: &str, pr_number: u64, head_sha: &str) -> String {
        format!("{repo}#{pr_number}@{}", head_sha.to_lowercase())
    }

    /// Returns true if the skip reason is new or changed (should emit an event).
    pub fn record_skip_reason(
        &mut self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        reason: &str,
    ) -> bool {
        let key = Self::skip_reason_key(repo, pr_number, head_sha);
        if self.data.last_skip_reasons.get(&key).map(String::as_str) == Some(reason) {
            return false;
        }
        self.data.last_skip_reasons.insert(key, reason.to_string());
        true
    }

    pub fn clear_skip_reason(&mut self, repo: &str, pr_number: u64, head_sha: &str) {
        let key = Self::skip_reason_key(repo, pr_number, head_sha);
        self.data.last_skip_reasons.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelFamily, ReviewStatus, Verdict};

    #[test]
    fn process_lock_prevents_concurrent_acquire() {
        let dir = std::env::temp_dir().join(format!("a2review-lock-test-{}", std::process::id()));
        let lock_path = dir.join("test.lock");
        let first = ProcessLock::try_acquire(&lock_path).unwrap();
        assert!(first.is_some());
        let second = ProcessLock::try_acquire(&lock_path).unwrap();
        assert!(second.is_none());
        // A child concurrently starting can temporarily inherit a descriptor for
        // the same open file description until exec closes it. Model that
        // deterministically rather than depending on the scheduler.
        let inherited = first.as_ref().unwrap().file.try_clone().unwrap();
        drop(first);
        let third = ProcessLock::try_acquire(&lock_path).unwrap();
        assert!(third.is_some());
        drop(inherited);
        drop(third);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn state_store_roundtrip_and_daily_count() {
        let dir = std::env::temp_dir().join(format!("a2review-store-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = StateStore::load(&dir).unwrap();
        let key = StateStore::record_key("owner/repo", 7, &"A".repeat(40), "v1");
        store.data.records.insert(
            key.clone(),
            ReviewRecord {
                schema_version: SCHEMA_VERSION,
                repo: "owner/repo".into(),
                pr_number: 7,
                head_sha: "a".repeat(40),
                policy_version: "v1".into(),
                base_sha: String::new(),
                impl_families: vec![ModelFamily::Claude],
                impl_label: "Claude Code".into(),
                reviewer_id: "agy-gemini".into(),
                reviewer_family: Some(ModelFamily::Gemini),
                reviewer_model: "gemini-4-neon-medium".into(),
                status: ReviewStatus::Passed,
                verdict: Some(Verdict::Pass),
                message: "ok".into(),
                deterministic_gate_status: Default::default(),
                round_number: 1,
                findings_count: 0,
                cross_family: true,
                retry_count: 0,
                updated_at: Utc::now(),
            },
        );
        store.increment_today("owner/repo");
        store.save().unwrap();

        let reloaded = StateStore::load(&dir).unwrap();
        assert_eq!(reloaded.data.schema_version, SCHEMA_VERSION);
        assert!(reloaded.data.records.contains_key(&key));
        assert_eq!(reloaded.today_count("owner/repo"), 1);
        let _ = fs::remove_dir_all(dir);
    }
}
