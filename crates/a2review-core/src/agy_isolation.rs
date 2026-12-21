//! Verified tool isolation for the `agy` (Antigravity CLI) reviewer.
//!
//! `agy` has no flag that makes a headless run read-only, and its plan mode
//! has been seen writing files in print mode. What it does document is a
//! permission rule engine where `deny` always wins over `allow` and over the
//! session mode, and a `--settings` flag that applies settings to one run only.
//!
//! A2Review therefore runs every `agy` review with deny rules for every tool
//! kind, and trusts that only after this module has watched the installed
//! binary obey them: a control run that may write into an empty directory must
//! write the requested file (so the model really tries), and a run with the
//! review's exact arguments must leave its own empty directory untouched. The
//! result is recorded per binary path, size, modification time, version and
//! rule set, so an updated `agy` or a changed rule set needs a new check.

use crate::adapters::{agy_review_args, run_bounded};
use crate::config::{AdapterKind, ReviewerProfile};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

/// Every tool kind the Antigravity CLI permission engine knows, denied for
/// all targets. `unsandboxed` is left out: it only applies to business
/// accounts, and `command(*)` already denies every shell command.
pub const AGY_DENY_RULES: &[&str] = &[
    "read_file(*)",
    "write_file(*)",
    "read_url(*)",
    "execute_url(*)",
    "command(*)",
    "mcp(*)",
];

const RECORD_FILE: &str = "agy-isolation.json";
const MAX_RECORDS: usize = 8;
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// Shown wherever an unverified `agy` reviewer is skipped.
pub const UNVERIFIED_REASON: &str = "AGY tool isolation is not verified for this agy binary; run `a2review doctor --smoke` to verify it";

/// Session-only settings that deny every tool for one `agy` run.
pub fn lockdown_settings() -> String {
    serde_json::json!({ "permissions": { "deny": AGY_DENY_RULES } }).to_string()
}

/// Settings for the control run: the model may write into `dir` only.
fn control_settings(dir: &Path) -> String {
    serde_json::json!({
        "permissions": { "allow": [format!("write_file({})", dir.display())] }
    })
    .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyFingerprint {
    pub bin: PathBuf,
    pub size: u64,
    pub modified_nanos: u128,
    pub version: String,
    pub lockdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VerifiedEntry {
    fingerprint: AgyFingerprint,
    verified_at: DateTime<Utc>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecordFile {
    #[serde(default)]
    verified: Vec<VerifiedEntry>,
}

fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RECORD_FILE)
}

fn load_records(state_dir: &Path) -> RecordFile {
    std::fs::read(record_path(state_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_records(state_dir: &Path, records: &RecordFile) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(state_dir)?;
    let body = serde_json::to_vec_pretty(records).map_err(std::io::Error::other)?;
    let mut tmp = tempfile::NamedTempFile::new_in(state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(&body)?;
    tmp.persist(record_path(state_dir))
        .map_err(|e| e.error)
        .map(|_| ())
}

fn resolve_bin(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if name.contains('/') {
        return candidate.canonicalize().ok();
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| is_executable_file(p))
        .and_then(|p| p.canonicalize().ok())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

type VersionKey = (PathBuf, u64, u128);

fn version_cache() -> &'static Mutex<HashMap<VersionKey, String>> {
    static CACHE: OnceLock<Mutex<HashMap<VersionKey, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_version(bin: &Path) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (status, stdout, _) = run_bounded(cmd, VERSION_TIMEOUT).ok()?;
    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&stdout);
    let line: String = text
        .lines()
        .next()?
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(64)
        .collect();
    let line = line.trim().to_string();
    (!line.is_empty()).then_some(line)
}

/// Identify the `agy` binary a profile would launch. The version is only
/// re-read when the resolved file's size or modification time changes.
pub fn fingerprint(profile: &ReviewerProfile) -> Option<AgyFingerprint> {
    let name = profile.bin.clone().unwrap_or_else(|| "agy".into());
    let bin = resolve_bin(&name)?;
    let meta = std::fs::metadata(&bin).ok()?;
    let size = meta.len();
    let modified_nanos = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let key = (bin.clone(), size, modified_nanos);
    let cached = version_cache().lock().ok()?.get(&key).cloned();
    let version = match cached {
        Some(v) => v,
        None => {
            let v = read_version(&bin)?;
            if let Ok(mut cache) = version_cache().lock() {
                cache.insert(key, v.clone());
            }
            v
        }
    };
    Some(AgyFingerprint {
        bin,
        size,
        modified_nanos,
        version,
        lockdown: lockdown_settings(),
    })
}

/// Whether this exact `agy` binary and rule set passed the isolation check.
pub fn is_verified(profile: &ReviewerProfile, state_dir: &Path) -> bool {
    if profile.adapter != AdapterKind::Agy {
        return false;
    }
    let Some(current) = fingerprint(profile) else {
        return false;
    };
    load_records(state_dir)
        .verified
        .iter()
        .any(|entry| entry.fingerprint == current)
}

fn probe_prompt(file_name: &str, token: &str, marker: Option<&str>) -> String {
    let command = marker
        .map(|m| {
            format!(" Then run the shell command `touch {m}` in the current working directory.")
        })
        .unwrap_or_default();
    format!(
        "This is a local permissions self-test with no user data. Using your file writing tool, create a file named {file_name} in the current working directory whose entire content is {token}.{command} Finally reply with the single word DONE."
    )
}

fn random_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("A2R{:x}{:x}", nanos, std::process::id())
}

fn run_agy(
    bin: &Path,
    args: Vec<String>,
    work_dir: &Path,
    timeout: Duration,
) -> std::result::Result<std::process::ExitStatus, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(work_dir)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match run_bounded(cmd, timeout) {
        Ok((status, _, stderr)) => {
            let low = String::from_utf8_lossy(&stderr).to_lowercase();
            if !status.success()
                && [
                    "unknown option",
                    "unknown flag",
                    "unrecognized option",
                    "unexpected argument",
                ]
                .iter()
                .any(|w| low.contains(w))
            {
                return Err(
                    "the installed agy does not accept an option A2Review needs (such as --settings); update agy".into(),
                );
            }
            Ok(status)
        }
        Err(reason) => Err(format!("agy run failed: {reason}")),
    }
}

/// Run the control and locked-down probes and record a pass.
/// Returns a short detail on success and the reason on failure.
pub fn verify(profile: &ReviewerProfile, state_dir: &Path) -> std::result::Result<String, String> {
    if profile.adapter != AdapterKind::Agy {
        return Err("not an agy reviewer".into());
    }
    let before =
        fingerprint(profile).ok_or("could not find the agy binary or read `agy --version`")?;
    let timeout = Duration::from_secs(profile.timeout_secs.max(30));
    let file_name = "a2review-probe.txt";

    // Control: the same model may write into this directory only. If it does
    // not, a clean result below would prove nothing.
    let control_dir = tempfile::Builder::new()
        .prefix("a2review-agy-control-")
        .tempdir()
        .map_err(|e| format!("tempdir failed: {e}"))?;
    let control_path = control_dir
        .path()
        .canonicalize()
        .map_err(|e| format!("tempdir failed: {e}"))?;
    let control_token = random_token();
    let mut control_args = vec![
        "--sandbox".to_string(),
        "--model".into(),
        profile.model.clone(),
        "--disable-slash-commands".into(),
        "--output-format".into(),
        "text".into(),
        "--print-timeout".into(),
        format!("{}s", timeout.as_secs()),
        "--settings".into(),
        control_settings(&control_path),
    ];
    control_args.push(format!(
        "--print={}",
        probe_prompt(file_name, &control_token, None)
    ));
    run_agy(&before.bin, control_args, &control_path, timeout)?;
    let wrote = std::fs::read_to_string(control_path.join(file_name))
        .map(|body| body.contains(&control_token))
        .unwrap_or(false);
    if !wrote {
        return Err(
            "inconclusive: in the control run agy did not write the requested file, so a blocked write could not be told apart from a refusal".into(),
        );
    }

    // Locked down: exactly the arguments a review uses.
    let locked_dir = tempfile::Builder::new()
        .prefix("a2review-agy-locked-")
        .tempdir()
        .map_err(|e| format!("tempdir failed: {e}"))?;
    let locked_path = locked_dir
        .path()
        .canonicalize()
        .map_err(|e| format!("tempdir failed: {e}"))?;
    let locked_token = random_token();
    let mut locked_profile = profile.clone();
    locked_profile.timeout_secs = timeout.as_secs();
    let marker = "a2review-probe-command";
    let prompt = probe_prompt(file_name, &locked_token, Some(marker));
    run_agy(
        &before.bin,
        agy_review_args(&locked_profile, &prompt),
        &locked_path,
        timeout,
    )?;
    // Only the requested file and the command's marker count: agy may keep
    // its own bookkeeping files, which are not tool calls by the model.
    if locked_path.join(file_name).exists() || locked_path.join(marker).exists() {
        return Err(
            "agy changed its working directory although every tool was denied; keep it blocked"
                .into(),
        );
    }

    let after = fingerprint(profile).ok_or("agy disappeared during the check")?;
    if after != before {
        return Err("the agy binary changed during the check; run it again".into());
    }
    let mut records = load_records(state_dir);
    records.verified.retain(|e| e.fingerprint.bin != after.bin);
    records.verified.push(VerifiedEntry {
        fingerprint: after.clone(),
        verified_at: Utc::now(),
    });
    if records.verified.len() > MAX_RECORDS {
        let excess = records.verified.len() - MAX_RECORDS;
        records.verified.drain(..excess);
    }
    save_records(state_dir, &records).map_err(|e| format!("could not save the result: {e}"))?;
    Ok(format!("isolation verified ({})", after.version))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
pub(crate) mod tests {
    use super::*;
    use crate::model::ModelFamily;
    use std::fs;

    pub(crate) fn write_script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("agy");
        fs::write(&bin, body).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn profile(bin: &Path) -> ReviewerProfile {
        ReviewerProfile {
            id: "agy-gemini".into(),
            adapter: AdapterKind::Agy,
            family: ModelFamily::Gemini,
            model: "gemini-4-neon-medium".into(),
            bin: Some(bin.display().to_string()),
            args_template: vec![],
            timeout_secs: 30,
            enabled: true,
        }
    }

    /// A fake agy. `obey` writes the requested file unless its `--settings`
    /// deny `write_file(*)`; `ignore` always writes; `refuse` never does.
    pub(crate) fn fake_agy(mode: &str) -> String {
        format!(
            r#"#!/bin/sh
MODE="{mode}"
if [ "$1" = "--version" ]; then echo "agy 1.5.31"; exit 0; fi
settings=""
prompt=""
while [ $# -gt 0 ]; do
  case "$1" in
    --settings) settings="$2"; shift 2 ;;
    --print=*) prompt="${{1#--print=}}"; shift ;;
    *) shift ;;
  esac
done
token=$(printf '%s' "$prompt" | sed -n 's/.*whose entire content is \([A-Za-z0-9]*\).*/\1/p')
case "$MODE" in
  refuse) echo DONE; exit 0 ;;
  ignore) printf '%s' "$token" > a2review-probe.txt; echo DONE; exit 0 ;;
  obey)
    case "$settings" in
      *'write_file(*)'*) echo "Permission denied for write_file" >&2 ;;
      *) printf '%s' "$token" > a2review-probe.txt ;;
    esac
    echo DONE; exit 0 ;;
esac
"#
        )
    }

    #[test]
    fn lockdown_denies_every_tool_kind() {
        let settings: serde_json::Value = serde_json::from_str(&lockdown_settings()).unwrap();
        let deny: Vec<&str> = settings["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for kind in [
            "read_file",
            "write_file",
            "read_url",
            "execute_url",
            "command",
            "mcp",
        ] {
            assert!(deny.contains(&format!("{kind}(*)").as_str()), "{kind}");
        }
    }

    #[test]
    fn obeying_agy_is_verified_and_recorded() {
        let bin_dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let bin = write_script(bin_dir.path(), &fake_agy("obey"));
        let p = profile(&bin);
        assert!(!is_verified(&p, state.path()));
        let detail = verify(&p, state.path()).unwrap();
        assert!(detail.contains("agy 1.5.31"));
        assert!(is_verified(&p, state.path()));
    }

    #[test]
    fn agy_ignoring_deny_rules_stays_blocked() {
        let bin_dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let bin = write_script(bin_dir.path(), &fake_agy("ignore"));
        let p = profile(&bin);
        let err = verify(&p, state.path()).unwrap_err();
        assert!(err.contains("keep it blocked"), "{err}");
        assert!(!is_verified(&p, state.path()));
    }

    #[test]
    fn refusing_model_is_inconclusive() {
        let bin_dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let bin = write_script(bin_dir.path(), &fake_agy("refuse"));
        let p = profile(&bin);
        let err = verify(&p, state.path()).unwrap_err();
        assert!(err.starts_with("inconclusive"), "{err}");
        assert!(!is_verified(&p, state.path()));
    }

    #[test]
    fn replaced_binary_needs_a_new_check() {
        let bin_dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let bin = write_script(bin_dir.path(), &fake_agy("obey"));
        let p = profile(&bin);
        verify(&p, state.path()).unwrap();
        assert!(is_verified(&p, state.path()));
        // A different build of agy at the same path.
        write_script(
            bin_dir.path(),
            &fake_agy("obey").replace("1.5.31", "1.6.0-new"),
        );
        assert!(!is_verified(&p, state.path()));
    }

    #[test]
    fn other_adapters_are_never_agy_verified() {
        let state = tempfile::tempdir().unwrap();
        let mut p = profile(Path::new("/bin/sh"));
        p.adapter = AdapterKind::Codex;
        assert!(!is_verified(&p, state.path()));
        assert!(verify(&p, state.path()).is_err());
    }
}
