use serde_json::Value;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const API: &str = "https://api.github.com/repos/Dobbymin/a2-review/releases/latest";
const DOWNLOAD: &str = "https://github.com/Dobbymin/a2-review/releases/download";
const MANIFEST: &str = "SHA256SUMS";
const SMALL_LIMIT: u64 = 128 * 1024;
const BINARY_LIMIT: u64 = 128 * 1024 * 1024;

type Version = [u64; 3];

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn semver(text: &str) -> Option<Version> {
    let mut pieces = text.split('.');
    let mut result = [0; 3];
    for part in &mut result {
        let value = pieces.next()?;
        if value.is_empty()
            || !value.bytes().all(|b| b.is_ascii_digit())
            || (value.len() > 1 && value.starts_with('0'))
        {
            return None;
        }
        *part = value.parse().ok()?;
    }
    pieces.next().is_none().then_some(result)
}

fn supported_asset() -> io::Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("a2review-aarch64-apple-darwin"),
        ("linux", "x86_64") if cfg!(target_env = "gnu") => Ok("a2review-x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") if cfg!(target_env = "gnu") => {
            Ok("a2review-aarch64-unknown-linux-gnu")
        }
        _ => Err(bad("Official updates are unavailable for this platform")),
    }
}

fn download(url: &str, limit: u64, output: &mut dyn Write) -> io::Result<()> {
    let mut child = Command::new("/usr/bin/curl")
        .env_clear()
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--location",
            "--max-redirs",
            "3",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "90",
            "--user-agent",
            "a2review-updater",
            "--max-filesize",
            &limit.to_string(),
            "--",
            url,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| bad(format!("Cannot run /usr/bin/curl: {e}")))?;
    let copied = io::copy(
        &mut child.stdout.take().expect("piped stdout").take(limit + 1),
        output,
    );
    if !matches!(copied, Ok(size) if size <= limit) {
        let _ = child.kill();
    }
    let status = child.wait()?;
    if copied? > limit {
        return Err(bad("Release download exceeded its size limit"));
    }
    if !status.success() {
        return Err(bad(format!("Official release download failed ({status})")));
    }
    Ok(())
}

fn checksum_text(value: &str) -> Option<&str> {
    (value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
    .then_some(value)
}

fn release_asset<'a>(release: &'a Value, name: &str, limit: u64) -> io::Result<(u64, &'a str)> {
    let assets = release["assets"]
        .as_array()
        .ok_or_else(|| bad("Missing release assets"))?;
    let mut matching = assets
        .iter()
        .filter(|asset| asset["name"].as_str() == Some(name));
    let asset = matching
        .next()
        .ok_or_else(|| bad(format!("Official release has no {name}")))?;
    if matching.next().is_some() {
        return Err(bad(format!("Duplicate official asset {name}")));
    }
    let size = asset["size"]
        .as_u64()
        .filter(|size| (1..=limit).contains(size))
        .ok_or_else(|| bad(format!("Invalid release asset size for {name}")))?;
    let digest = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .and_then(checksum_text)
        .ok_or_else(|| {
            bad(format!(
                "Missing or invalid official SHA-256 digest for {name}"
            ))
        })?;
    Ok((size, digest))
}

fn manifest_digest<'a>(manifest: &'a str, name: &str) -> io::Result<&'a str> {
    let mut matches = manifest.lines().filter_map(|line| {
        let (digest, file) = line.split_once(' ')?;
        let file = file.strip_prefix(' ').or_else(|| file.strip_prefix('*'))?;
        (file == name).then_some(digest)
    });
    let digest = matches
        .next()
        .and_then(checksum_text)
        .ok_or_else(|| bad("Invalid or missing asset checksum in SHA256SUMS"))?;
    if matches.next().is_some() {
        return Err(bad("Duplicate asset checksum in SHA256SUMS"));
    }
    Ok(digest)
}

// Use the platform's bundled checksum utility, without PATH or user configuration.
fn file_digest(file: &mut File) -> io::Result<String> {
    file.seek(SeekFrom::Start(0))?;
    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/shasum");
        c.args(["-a", "256"]);
        c
    } else {
        Command::new("/usr/bin/sha256sum")
    };
    let output = command
        .env_clear()
        .stdin(file.try_clone()?)
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(bad("System checksum utility failed"));
    }
    String::from_utf8_lossy(&output.stdout)
        .split_ascii_whitespace()
        .next()
        .and_then(checksum_text)
        .map(str::to_owned)
        .ok_or_else(|| bad("Invalid output from system checksum utility"))
}

fn validate_file(file: &mut File, size: u64, digest: &str) -> io::Result<()> {
    file.flush()?;
    if file.metadata()?.len() != size || file_digest(file)? != digest {
        return Err(bad("Release asset failed size or SHA-256 verification"));
    }
    Ok(())
}

fn identity(metadata: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    )
}

fn check_target(path: &Path) -> io::Result<Metadata> {
    if !path.is_absolute()
        || path.file_name().and_then(|s| s.to_str()) != Some("a2review")
        || path.canonicalize()? != path
    {
        return Err(bad(
            "Update requires an absolute non-symlink a2review installation path",
        ));
    }
    let metadata = path.symlink_metadata()?;
    let dir = path
        .parent()
        .ok_or_else(|| bad("Missing installation directory"))?
        .metadata()?;
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || !dir.is_dir()
        || metadata.uid() != uid
        || dir.uid() != uid
        || dir.mode() & 0o022 != 0
        || metadata.mode() & 0o7022 != 0
        || metadata.mode() & 0o100 == 0
    {
        return Err(bad(
            "Update requires a user-owned executable and a non-shared installation directory",
        ));
    }
    Ok(metadata)
}

struct TransactionLock {
    path: PathBuf,
    identity: (u64, u64),
}

impl Drop for TransactionLock {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| meta.is_dir() && (meta.dev(), meta.ino()) == self.identity)
        {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn transaction_lock(parent: &Path) -> io::Result<TransactionLock> {
    // The shell bootstrap takes the same portable, atomic directory lock.
    let path = parent.join(".a2review-install.lock");
    DirBuilder::new().mode(0o700).create(&path).map_err(|e| {
        bad(format!(
            "Another installation or update may be running: {e}"
        ))
    })?;
    let meta = fs::symlink_metadata(&path)?;
    Ok(TransactionLock {
        path,
        identity: (meta.dev(), meta.ino()),
    })
}

pub(crate) fn restore_probe_signal_mask(command: &mut Command, previous: libc::sigset_t) {
    // SAFETY: the post-fork hook uses only an async-signal-safe syscall,
    // fixed captured data, and errno. The child does not retain the
    // updater's temporary critical-section signal mask.
    unsafe {
        command.pre_exec(move || {
            if libc::sigprocmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut()) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
}

fn verify_version(
    path: &Path,
    expected: &str,
    scratch: &Path,
    previous_mask: Option<libc::sigset_t>,
) -> io::Result<()> {
    // The downloaded executable is run only after verifying its authenticated release digest.
    let mut output = tempfile::tempfile_in(scratch)?;
    let mut command = Command::new(path);
    if let Some(previous) = previous_mask {
        restore_probe_signal_mask(&mut command, previous);
    }
    let mut child = command
        .env_clear()
        .current_dir(scratch)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(output.try_clone()?)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if output.metadata()?.len() > 256 || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(bad(
                "Release binary version check exceeded its time or output limit",
            ));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut version = String::new();
    output.seek(SeekFrom::Start(0))?;
    output.take(257).read_to_string(&mut version)?;
    if !status.success() || version.trim_end_matches(['\r', '\n']) != format!("a2review {expected}")
    {
        return Err(bad("Release binary did not report the expected version"));
    }
    Ok(())
}

pub struct PreparedUpdate {
    path: PathBuf,
    pending: Option<tempfile::TempDir>,
    version: String,
    before: Metadata,
    activated: Option<Metadata>,
    _lock: TransactionLock,
}

impl PreparedUpdate {
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn target(&self) -> &Path {
        &self.path
    }

    pub fn activated_generation(&self) -> Option<String> {
        self.activated
            .as_ref()
            .map(|meta| format!("{}:{}", meta.dev(), meta.ino()))
    }

    pub fn activate(&mut self) -> io::Result<()> {
        let pending = self.pending.as_ref().expect("update staging directory");
        let before = check_target(&self.path)?;
        if self.activated.is_some() || identity(&before) != identity(&self.before) {
            return Err(bad("The a2review installation changed before activation"));
        }
        let staged = pending.path().join("candidate");
        let staged_metadata = staged.symlink_metadata()?;
        let backup = pending.path().join("previous");
        fs::hard_link(&self.path, &backup)?;
        if identity(&backup.symlink_metadata()?) != identity(&self.before) {
            return Err(bad("The a2review installation changed during activation"));
        }
        fs::rename(staged, &self.path)?;
        self.activated = Some(staged_metadata);
        Ok(())
    }

    pub fn rollback(&mut self) -> io::Result<()> {
        let Some(activated) = &self.activated else {
            return Ok(());
        };
        let backup = self
            .pending
            .as_ref()
            .expect("update staging directory")
            .path()
            .join("previous");
        let attempt = || {
            let current = check_target(&self.path)?;
            if identity(&current) != identity(activated)
                || identity(&backup.symlink_metadata()?) != identity(&self.before)
            {
                return Err(bad(
                    "The a2review installation or backup changed after activation",
                ));
            }
            fs::rename(&backup, &self.path)
        };
        attempt().map_err(|e| {
            bad(format!(
                "{e}; previous a2review binary kept at {}",
                backup.display()
            ))
        })?;
        self.activated = None;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        if self.activated.is_none() {
            return Err(bad("Cannot finish an update that was not activated"));
        }
        self.activated = None;
        self.pending
            .take()
            .expect("update staging directory")
            .close()
    }
}

impl Drop for PreparedUpdate {
    fn drop(&mut self) {
        if self.activated.is_some() {
            // Never delete the recovery binary unless restart was confirmed or rollback succeeded.
            let _ = self
                .pending
                .take()
                .expect("update staging directory")
                .keep();
        }
    }
}

pub fn verify_installed(
    path: &Path,
    version: &str,
    previous_mask: libc::sigset_t,
) -> io::Result<()> {
    check_target(path)?;
    let dir = path
        .parent()
        .ok_or_else(|| bad("Missing installation directory"))?;
    verify_version(path, version, dir, Some(previous_mask))
}

pub fn prepare_update(current: &Path, version: &str) -> io::Result<Option<PreparedUpdate>> {
    prepare_with(current, version, supported_asset()?, download)
}

type Downloader<'a> = dyn FnMut(&str, u64, &mut dyn Write) -> io::Result<()> + 'a;

fn prepare_with(
    current: &Path,
    version: &str,
    asset: &str,
    mut fetch: impl FnMut(&str, u64, &mut dyn Write) -> io::Result<()>,
) -> io::Result<Option<PreparedUpdate>> {
    let installed =
        semver(version).ok_or_else(|| bad("Installed version is not a stable release version"))?;
    // A concurrent updater may swap the binary during the metadata request.
    let before = check_target(current);
    let mut bytes = Vec::new();
    fetch(API, SMALL_LIMIT, &mut bytes)?;
    let release: Value = serde_json::from_slice(&bytes)?;
    if release["draft"].as_bool() != Some(false) || release["prerelease"].as_bool() != Some(false) {
        return Err(bad("GitHub response was not a published stable release"));
    }
    let tag = release["tag_name"]
        .as_str()
        .ok_or_else(|| bad("Missing release version"))?;
    let next = tag
        .strip_prefix('v')
        .ok_or_else(|| bad("Unsupported official release tag"))?;
    let new = semver(next).ok_or_else(|| bad("Unsupported official release version"))?;
    if new == installed {
        return Ok(None);
    }
    if new < installed {
        return Err(bad("Refusing to downgrade a2review"));
    }
    let (size, digest) = release_asset(&release, asset, BINARY_LIMIT)?;
    let (manifest_size, official_manifest_digest) = release_asset(&release, MANIFEST, SMALL_LIMIT)?;

    let before = before?;
    let parent = current
        .parent()
        .ok_or_else(|| bad("Missing installation directory"))?;
    let lock = transaction_lock(parent)?;
    if identity(&before) != identity(&check_target(current)?) {
        return Err(bad(
            "The a2review installation changed while acquiring the update lock",
        ));
    }
    let pending = tempfile::Builder::new()
        .prefix(".a2review-pending-")
        .tempdir_in(parent)?;
    let base = format!("{DOWNLOAD}/{tag}");
    let mut manifest = tempfile::tempfile_in(pending.path())?;
    fetch_verified(
        &mut fetch,
        &base,
        MANIFEST,
        manifest_size,
        official_manifest_digest,
        &mut manifest,
    )?;
    manifest.seek(SeekFrom::Start(0))?;
    let mut manifest_text = String::new();
    manifest
        .take(SMALL_LIMIT + 1)
        .read_to_string(&mut manifest_text)?;
    if manifest_digest(&manifest_text, asset)? != digest {
        return Err(bad(
            "Asset checksum does not match the official release metadata",
        ));
    }
    let candidate = pending.path().join("candidate");
    let mut binary = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&candidate)?;
    fetch_verified(&mut fetch, &base, asset, size, digest, &mut binary)?;
    binary.set_permissions(fs::Permissions::from_mode(before.mode() & 0o777))?;
    binary.sync_all()?;
    drop(binary);
    verify_version(&candidate, next, pending.path(), None)?;
    Ok(Some(PreparedUpdate {
        path: current.to_owned(),
        pending: Some(pending),
        version: next.to_owned(),
        before,
        activated: None,
        _lock: lock,
    }))
}

fn fetch_verified(
    fetch: &mut Downloader<'_>,
    base: &str,
    name: &str,
    size: u64,
    digest: &str,
    file: &mut File,
) -> io::Result<()> {
    fetch(&format!("{base}/{name}"), size, file)?;
    validate_file(file, size, digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ASSET: &str = "a2review-aarch64-apple-darwin";
    const NEW: &[u8] = b"#!/bin/sh\nprintf 'a2review 1.2.3\\n'\n# a\n";

    fn executable(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn digest(data: &[u8], dir: &Path) -> String {
        let mut file = tempfile::tempfile_in(dir).unwrap();
        file.write_all(data).unwrap();
        file_digest(&mut file).unwrap()
    }

    fn fixture(
        dir: &Path,
        data: &[u8],
        delivered: &[u8],
        target: &Path,
    ) -> io::Result<Option<PreparedUpdate>> {
        let asset_digest = digest(data, dir);
        let manifest = format!("{asset_digest}  {ASSET}\n");
        let manifest_digest = digest(manifest.as_bytes(), dir);
        let metadata = json!({
            "draft": false,
            "prerelease": false,
            "tag_name": "v1.2.3",
            "assets": [
                {"name": ASSET, "size": data.len(), "digest": format!("sha256:{asset_digest}")},
                {"name": MANIFEST, "size": manifest.len(), "digest": format!("sha256:{manifest_digest}")}
            ]
        });
        prepare_with(target, "1.2.2", ASSET, |url, _, out| {
            if url == API {
                out.write_all(metadata.to_string().as_bytes())
            } else if url == format!("{DOWNLOAD}/v1.2.3/{ASSET}") {
                out.write_all(delivered)
            } else if url == format!("{DOWNLOAD}/v1.2.3/{MANIFEST}") {
                out.write_all(manifest.as_bytes())
            } else {
                panic!("Unexpected request {url}");
            }
        })
    }

    #[test]
    fn checks_activate_and_rollback_keep_original_identity() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let binary = dir.join("a2review");
        executable(&binary, b"old");
        let old = fs::metadata(&binary).unwrap();
        let mut update = fixture(&dir, NEW, NEW, &binary).unwrap().unwrap();
        assert_eq!(update.version(), "1.2.3");
        assert_eq!(update.target(), &binary);
        assert!(transaction_lock(&dir).is_err());
        assert_eq!(fs::read(&binary).unwrap(), b"old");
        update.activate().unwrap();
        assert_eq!(fs::read(&binary).unwrap(), NEW);
        update.rollback().unwrap();
        assert_eq!(identity(&fs::metadata(&binary).unwrap()), identity(&old));
        assert_eq!(fs::read(binary).unwrap(), b"old");
    }

    #[test]
    fn digest_failure_or_replacement_does_not_change_installed_binary() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let binary = dir.join("a2review");
        executable(&binary, b"old");
        let mut corrupt = NEW.to_vec();
        // Same size and version output; only the expected digest can reject this.
        let comment_byte = corrupt.len() - 2;
        corrupt[comment_byte] = b'b';
        assert!(fixture(&dir, NEW, &corrupt, &binary).is_err());
        assert_eq!(fs::read(&binary).unwrap(), b"old");
        let mut update = fixture(&dir, NEW, NEW, &binary).unwrap().unwrap();
        let replacement = dir.join("replacement");
        executable(&replacement, b"new installation");
        fs::rename(replacement, &binary).unwrap();
        assert!(update.activate().is_err());
        assert_eq!(fs::read(binary).unwrap(), b"new installation");
    }

    #[test]
    fn rollback_conflict_preserves_backup_and_successful_finish_removes_backup() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let binary = dir.join("a2review");
        executable(&binary, b"old");
        let mut update = fixture(&dir, NEW, NEW, &binary).unwrap().unwrap();
        let recovery = update.pending.as_ref().unwrap().path().join("previous");
        update.activate().unwrap();
        let replacement = dir.join("replacement");
        executable(&replacement, b"new installation");
        fs::rename(replacement, &binary).unwrap();
        assert!(update.rollback().is_err());
        drop(update);
        assert_eq!(fs::read(recovery).unwrap(), b"old");
        let mut update = fixture(&dir, NEW, NEW, &binary).unwrap().unwrap();
        let staging = update.pending.as_ref().unwrap().path().to_owned();
        update.activate().unwrap();
        update.finish().unwrap();
        assert!(!staging.exists());
        assert_eq!(fs::read(binary).unwrap(), NEW);
    }

    #[test]
    fn installation_change_during_metadata_fetch_blocks_update_before_asset_download() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let binary = dir.join("a2review");
        executable(&binary, b"old");
        let other = dir.join("other");
        executable(&other, b"newer installation");
        let asset_digest = digest(NEW, &dir);
        let manifest = format!("{asset_digest}  {ASSET}\n");
        let manifest_digest = digest(manifest.as_bytes(), &dir);
        let metadata = json!({
            "draft": false, "prerelease": false, "tag_name": "v1.2.3",
            "assets": [
                {"name": ASSET, "size": NEW.len(), "digest": format!("sha256:{asset_digest}")},
                {"name": MANIFEST, "size": manifest.len(), "digest": format!("sha256:{manifest_digest}")}
            ]
        });
        let result = prepare_with(&binary, "1.2.2", ASSET, |url, _, out| {
            assert_eq!(url, API, "must fail before downloading assets");
            fs::rename(&other, &binary)?;
            out.write_all(metadata.to_string().as_bytes())
        });
        assert!(matches!(result, Err(e) if e.to_string().contains("changed while acquiring")));
        assert_eq!(fs::read(&binary).unwrap(), b"newer installation");
    }

    #[test]
    fn equal_version_does_not_require_installation_or_fetch_assets() {
        let result = prepare_with(Path::new("unused"), "1.2.3", ASSET, |u, _, out| {
            assert_eq!(u, API);
            out.write_all(br#"{"draft":false,"prerelease":false,"tag_name":"v1.2.3"}"#)
        });
        assert!(result.unwrap().is_none());
        assert!(semver("01.2.3").is_none());
        assert!(semver("1.2.3-alpha").is_none());
    }
}
