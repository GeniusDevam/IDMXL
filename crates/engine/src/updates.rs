//! Signed release metadata, a monotonic receipt and paired, non-destructive recovery.
//!
//! A release is trusted because its description carries this project's Ed25519
//! signature, and the installer matches the size and SHA-256 in that description.
//! A Windows publisher certificate is checked as well once the project has one.
use crate::{AddJob, Engine, RunOptions, Store, platform, small_http};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseConfig {
    pub endpoint: String,
    pub artifact_origin: String,
    pub public_key: String,
    /// Set only when installers carry a Windows publisher certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_thumbprint: Option<String>,
    pub channel: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub product: String,
    pub channel: String,
    pub target: String,
    pub version: String,
    pub sequence: u64,
    pub issued: i64,
    pub expires: i64,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub notes: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub payload: String,
    pub signature: String,
}
#[derive(Default, Serialize, Deserialize)]
struct Watermark {
    sequence: u64,
    payload_hash: String,
    issued: i64,
}
#[derive(Serialize)]
pub struct UpdateView {
    pub current: &'static str,
    pub available: bool,
    pub version: String,
    pub notes: String,
    pub size: u64,
}
#[derive(Serialize)]
pub struct UpdateProgress {
    pub received: u64,
    pub total: u64,
}
/// A verified installer, ready to run.
pub struct Installer {
    pub path: PathBuf,
    pub sha256: String,
    pub certificate_thumbprint: Option<String>,
}
/// What to put back once the app has restarted.
#[derive(Default, Serialize, Deserialize)]
struct Pending {
    version: String,
    queue_running: bool,
    jobs: Vec<String>,
}
#[derive(Clone, Serialize)]
pub struct UpdateOutcome {
    pub version: String,
    pub installed: bool,
}
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where this project publishes releases, and the key that must have signed them.
const AUTHORITY: &str = include_str!("../release.json");
/// A static host cannot re-sign a release every fortnight. This bounds how long
/// an old description stays acceptable without making a quiet year look broken.
const VALIDITY_DAYS: i64 = 400;
/// Older recovery copies are removed after a successful update.
const RECOVERY_COPIES: usize = 3;
fn https(value: &str) -> Result<url::Url> {
    let u = platform::checked_url(value)?;
    if u.scheme() != "https" || u.fragment().is_some() {
        bail!("invalid_release_configuration");
    }
    Ok(u)
}
pub fn configuration() -> Result<ReleaseConfig> {
    #[cfg(feature = "fault-injection")]
    if let Ok(text) = std::env::var("IDMXL_TEST_RELEASE_CONFIG") {
        return parse_config(&text);
    }
    parse_config(AUTHORITY)
}
fn parse_config(text: &str) -> Result<ReleaseConfig> {
    let config: ReleaseConfig =
        serde_json::from_str(text).context("invalid_release_configuration")?;
    validate_config(&config)?;
    Ok(config)
}
fn validate_config(config: &ReleaseConfig) -> Result<()> {
    https(&config.endpoint)?;
    let origin = https(&config.artifact_origin)?;
    if origin.as_str().trim_end_matches('/') != origin.origin().ascii_serialization()
        || config.channel != "stable"
        || config
            .certificate_thumbprint
            .as_ref()
            .is_some_and(|t| t.len() != 40 || !t.bytes().all(|b| b.is_ascii_hexdigit()))
        || !STANDARD
            .decode(&config.public_key)
            .is_ok_and(|b| b.len() == 32)
    {
        bail!("invalid_release_configuration");
    }
    Ok(())
}
fn verify(
    config: &ReleaseConfig,
    bytes: &[u8],
    now: i64,
    watermark: &Watermark,
) -> Result<Manifest> {
    validate_config(config)?;
    if bytes.len() > 96 * 1024 {
        bail!("invalid_update_manifest");
    }
    let envelope: Envelope = serde_json::from_slice(bytes).context("invalid_update_manifest")?;
    let payload = STANDARD
        .decode(envelope.payload)
        .context("invalid_update_signature")?;
    let signature = Signature::from_slice(
        &STANDARD
            .decode(envelope.signature)
            .context("invalid_update_signature")?,
    )
    .context("invalid_update_signature")?;
    let key: [u8; 32] = STANDARD
        .decode(&config.public_key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid_release_configuration"))?;
    VerifyingKey::from_bytes(&key)
        .context("invalid_release_configuration")?
        .verify_strict(&payload, &signature)
        .context("invalid_update_signature")?;
    let release: Manifest = serde_json::from_slice(&payload).context("invalid_update_manifest")?;
    let version = semver::Version::parse(&release.version).context("invalid_update_manifest")?;
    let url = https(&release.url)?;
    if release.sequence == 0
        || release.product != "dev.idmxl.desktop"
        || release.channel != config.channel
        || release.target != "windows-x86_64"
        || !version.pre.is_empty()
        || !version.build.is_empty()
        || url.origin().ascii_serialization() != config.artifact_origin.trim_end_matches('/')
        || url.query().is_some()
        || release.size == 0
        || release.size > 512 * 1024 * 1024
        || release.sha256.len() != 64
        || !release.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || release.notes.len() > 8192
    {
        bail!("invalid_update_manifest");
    }
    if release.issued > now.saturating_add(300_000)
        || release.expires <= now
        || release.expires <= release.issued
        || release.expires.saturating_sub(release.issued) > VALIDITY_DAYS * 86_400_000
        || now < watermark.issued.saturating_sub(300_000)
    {
        bail!("update_metadata_expired_or_clock_invalid");
    }
    let payload_hash = format!("{:x}", Sha256::digest(&payload));
    if release.sequence < watermark.sequence
        || release.sequence == watermark.sequence
            && watermark.sequence != 0
            && watermark.payload_hash != payload_hash
        || release.issued < watermark.issued
    {
        bail!("update_rollback_rejected");
    }
    Ok(release)
}
/// Only a higher version is ever offered or installed.
fn newer(release: &Manifest, current: &str) -> Result<bool> {
    Ok(semver::Version::parse(&release.version)? > semver::Version::parse(current)?)
}
fn setting(store: &Store, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(store
        .db
        .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()?)
}
fn save(db: &rusqlite::Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [key, value],
    )?;
    Ok(())
}
fn watermark(store: &Store) -> Result<Watermark> {
    match setting(store, "update_watermark")? {
        None => Ok(Watermark::default()),
        Some(s) => serde_json::from_str(&s).context("invalid_update_receipt"),
    }
}
pub fn check(profile: &Path) -> Result<UpdateView> {
    let config = configuration()?;
    let (_, bytes) = small_http::fetch(&config.endpoint, 96 * 1024, true)
        .context("update_server_unavailable")?;
    let store = Store::open(profile)?;
    let tx = store.write_transaction()?;
    let release = verify(&config, &bytes, crate::store::now(), &watermark(&store)?)?;
    let envelope: Envelope = serde_json::from_slice(&bytes)?;
    let mark = Watermark {
        sequence: release.sequence,
        payload_hash: format!("{:x}", Sha256::digest(STANDARD.decode(envelope.payload)?)),
        issued: release.issued,
    };
    save(&tx, "update_watermark", &serde_json::to_string(&mark)?)?;
    save(&tx, "update_candidate", &String::from_utf8(bytes)?)?;
    tx.commit()?;
    Ok(UpdateView {
        current: VERSION,
        available: newer(&release, VERSION)?,
        version: release.version,
        notes: release.notes,
        size: release.size,
    })
}
/// The release found by the last check, verified again.
fn candidate(profile: &Path, config: &ReleaseConfig) -> Result<Manifest> {
    let store = Store::open(profile)?;
    let bytes = setting(&store, "update_candidate")?.context("check_updates_first")?;
    verify(
        config,
        bytes.as_bytes(),
        crate::store::now(),
        &watermark(&store)?,
    )
}
/// One folder per installer, so an interrupted download continues.
fn download_directory(profile: &Path, release: &Manifest) -> PathBuf {
    profile
        .join("updates")
        .join(format!("download-{}", &release.sha256[..16]))
}
pub fn progress(profile: &Path) -> Result<Option<UpdateProgress>> {
    let release = candidate(profile, &configuration()?)?;
    let transfer = download_directory(profile, &release).join("transfer");
    if !transfer.join("jobs.db").is_file() {
        return Ok(None);
    }
    Ok(Store::open(&transfer)?
        .list()?
        .first()
        .map(|job| UpdateProgress {
            received: job.received_bytes.parse().unwrap_or(0),
            total: release.size,
        }))
}
/// Download the release, or continue, or confirm the copy that is already here.
pub fn download(profile: &Path, version: &str) -> Result<Installer> {
    let config = configuration()?;
    let release = candidate(profile, &config)?;
    if release.version != version || !newer(&release, VERSION)? {
        bail!("update_selection_changed");
    }
    std::fs::create_dir_all(profile.join("updates"))?;
    let lease = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(profile.join("updates/download.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lease).context("update_in_progress")?;
    let directory = download_directory(profile, &release);
    let destination = directory.join("IDMXL-setup.exe");
    let ready =
        || hash(&destination).is_ok_and(|digest| digest.eq_ignore_ascii_case(&release.sha256));
    if !ready() {
        let speed = Store::open(profile)?.global_speed_limit()?;
        let continued = directory.join("transfer/jobs.db").is_file();
        let mut result = transfer(&directory, &destination, &release, speed);
        let interrupted = result
            .as_ref()
            .is_err_and(|e| e.to_string() == "update_download_interrupted");
        if continued && !interrupted && !ready() {
            // Whatever was left behind did not help. Start once more from nothing.
            std::fs::remove_dir_all(&directory)?;
            result = transfer(&directory, &destination, &release, speed);
        }
        result?;
        if !ready() {
            bail!("update_download_changed");
        }
    }
    if destination.metadata()?.len() != release.size {
        bail!("update_size_mismatch");
    }
    if let Some(thumbprint) = &config.certificate_thumbprint {
        verify_authenticode(&destination, thumbprint)?;
    }
    // Another check may have accepted newer release information meanwhile.
    if candidate(profile, &config)?.sha256 != release.sha256 {
        bail!("update_selection_changed");
    }
    Ok(Installer {
        path: destination,
        sha256: release.sha256.clone(),
        certificate_thumbprint: config.certificate_thumbprint,
    })
}
fn transfer(directory: &Path, destination: &Path, release: &Manifest, speed: u64) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let store = Store::open(&directory.join("transfer"))?;
    store.recover_active()?;
    let id = match store.list()?.first() {
        // The file was removed or changed after it had finished.
        Some(job) if job.state == "completed" => bail!("update_download_changed"),
        Some(job) => {
            if job.state != "queued" {
                store.request(&job.id, "queued")?;
            }
            job.id.clone()
        }
        None => {
            let job = store.add(AddJob {
                url: release.url.clone(),
                destination: destination.to_path_buf(),
                replayable: true,
                expected_sha256: Some(release.sha256.clone()),
            })?;
            store
                .db
                .execute("UPDATE jobs SET public_only=1 WHERE id=?1", [&job.id])?;
            job.id
        }
    };
    let result = Engine::new(store).run(
        &id,
        RunOptions {
            speed_limit_bytes: speed,
            // Somebody is watching this one. Say so soon when nothing arrives;
            // what is already here stays for the next attempt.
            recovery_timeout: std::time::Duration::from_secs(30),
            ..Default::default()
        },
    );
    match result {
        Ok(job) if job.state == "completed" => Ok(()),
        // The server sent a different file than the one that was signed.
        Err(error)
            if ["digest_mismatch", "resource_changed"].contains(&error.to_string().as_str()) =>
        {
            bail!("update_download_changed")
        }
        Err(error) if error.to_string() == "insufficient_disk_space" => Err(error),
        _ => bail!("update_download_interrupted"),
    }
}
pub fn verify_authenticode(path: &Path, thumbprint: &str) -> Result<()> {
    let directory = path.parent().context("invalid_update_artifact")?;
    let script = directory.join(format!("verify-{}.ps1", uuid::Uuid::new_v4()));
    use std::io::Write;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&script)?;
    file.write_all(include_bytes!("../../../scripts/verify-authenticode.ps1"))?;
    file.sync_all()?;
    drop(file);
    let system =
        PathBuf::from(std::env::var_os("SystemRoot").context("signature_verification_failed")?)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = Command::new(system);
    // Windows clients refuse all scripts by default. This applies to the one
    // process that runs our own bundled script, not to the computer.
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .arg("-Installer")
        .arg(path)
        .arg("-Thumbprint")
        .arg(thumbprint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let status = command.status().context("signature_verification_failed")?;
    let _ = std::fs::remove_file(script);
    if !status.success() {
        bail!("signature_verification_failed");
    }
    Ok(())
}
/// Pause managed work for an installation, remembering what was running.
pub fn suspend(profile: &Path, version: &str) -> Result<()> {
    let store = Store::open(profile)?;
    let mut pending = Pending {
        version: version.into(),
        queue_running: store.queue_running()?,
        jobs: Vec::new(),
    };
    let active: Vec<_> = store
        .list()?
        .into_iter()
        .filter(|job| matches!(job.state.as_str(), "downloading" | "verifying"))
        .map(|job| job.id)
        .collect();
    pending.jobs.clone_from(&active);
    save(
        &store.db,
        "update_pending",
        &serde_json::to_string(&pending)?,
    )?;
    store.set_queue_running(false)?;
    for id in active {
        let _ = store.request(&id, "paused");
    }
    Ok(())
}
/// Undo `suspend`: after the restart, or when an update could not go ahead.
/// Says whether the version the user asked for is the one now running.
pub fn resume(profile: &Path, engine: &Path) -> Result<Option<UpdateOutcome>> {
    let store = Store::open(profile)?;
    let Some(text) = setting(&store, "update_pending")? else {
        return Ok(None);
    };
    store
        .db
        .execute("DELETE FROM settings WHERE key='update_pending'", [])?;
    let pending: Pending = serde_json::from_str(&text).context("invalid_update_receipt")?;
    store.recover_active()?;
    for id in &pending.jobs {
        // A job that finished or was removed meanwhile needs nothing. Without a
        // running queue, these had been started one by one.
        let _ = if pending.queue_running {
            store.request(id, "queued").map(|_| ())
        } else {
            crate::application::control_download(&store, engine, id, "start")
        };
    }
    if pending.queue_running {
        store.set_queue_running(true)?;
    }
    let installed = pending.version == VERSION;
    if installed {
        tidy(profile);
    }
    Ok(Some(UpdateOutcome {
        version: pending.version,
        installed,
    }))
}
/// Finished installers go at once; the newest recovery copies stay.
fn tidy(profile: &Path) {
    let Ok(entries) = std::fs::read_dir(profile.join("updates")) else {
        return;
    };
    let mut copies = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if platform::is_reparse(&path).unwrap_or(true) || !path.is_dir() {
            continue;
        }
        if name.starts_with("download-") {
            let _ = std::fs::remove_dir_all(&path);
        } else if name.starts_with("recovery-")
            && let Ok(created) = path
                .join("recovery.receipt")
                .metadata()
                .and_then(|m| m.modified())
        {
            copies.push((created, path));
        }
    }
    copies.sort_by_key(|copy| std::cmp::Reverse(copy.0));
    for (_, path) in copies.into_iter().skip(RECOVERY_COPIES) {
        let _ = std::fs::remove_dir_all(path);
    }
}
#[derive(Serialize, Deserialize)]
struct Recovery {
    version: String,
    schema: u32,
    database_sha256: String,
    files: Vec<(String, String)>,
}
fn hash(path: &Path) -> Result<String> {
    let f = File::open(path)?;
    platform::hash_extent(&f, 0, f.metadata()?.len())
}
pub fn snapshot(profile: &Path, installed: &Path) -> Result<PathBuf> {
    let mut locks = Vec::new();
    for name in ["maintenance.lock", "engine.lock", "scheduler.lock"] {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(profile.join(name))?;
        fs2::FileExt::try_lock_exclusive(&lock).context("update_requires_idle_app")?;
        locks.push(lock);
    }
    let db = rusqlite::Connection::open(profile.join("jobs.db"))?;
    let schema: u32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if schema > crate::store::SCHEMA_VERSION || integrity != "ok" {
        bail!("update_backup_failed");
    }
    let directory = profile
        .join("updates")
        .join(format!("recovery-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(directory.join("previous/media"))?;
    let backup = directory.join("jobs.sqlite");
    db.execute(
        "VACUUM INTO ?1",
        [backup.to_str().context("non_unicode_path")?],
    )?;
    let mut files = Vec::new();
    for name in [
        "idmxl-desktop.exe",
        "idmxl.exe",
        "media/ffmpeg.exe",
        "media/ffprobe.exe",
    ] {
        let from = installed.join(name);
        if !from.is_file() {
            bail!("update_backup_failed");
        }
        if platform::is_reparse(&from)? {
            bail!("update_backup_failed");
        }
        let to = directory.join("previous").join(name);
        std::fs::copy(&from, &to)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&to)?
            .sync_all()?;
        files.push((name.into(), hash(&to)?));
    }
    let receipt = Recovery {
        version: VERSION.into(),
        schema,
        database_sha256: hash(&backup)?,
        files,
    };
    std::fs::write(
        directory.join("recovery.receipt"),
        platform::protect(&serde_json::to_vec(&receipt)?)?,
    )?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.join("recovery.receipt"))?
        .sync_all()?;
    Ok(directory)
}
pub fn restore(directory: &Path) -> Result<PathBuf> {
    let directory = directory.canonicalize()?;
    let bytes = std::fs::read(directory.join("recovery.receipt"))?;
    if bytes.len() > 65536 {
        bail!("invalid_update_receipt");
    }
    let receipt: Recovery =
        serde_json::from_slice(&platform::unprotect(&bytes)?).context("invalid_update_receipt")?;
    if receipt.schema > crate::store::SCHEMA_VERSION
        || receipt.files.len() != 4
        || hash(&directory.join("jobs.sqlite"))? != receipt.database_sha256
    {
        bail!("update_backup_changed");
    }
    for (name, digest) in &receipt.files {
        if ![
            "idmxl-desktop.exe",
            "idmxl.exe",
            "media/ffmpeg.exe",
            "media/ffprobe.exe",
        ]
        .contains(&name.as_str())
            || hash(&directory.join("previous").join(name))? != *digest
        {
            bail!("update_backup_changed");
        }
    }
    let db = rusqlite::Connection::open_with_flags(
        directory.join("jobs.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    if db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? != receipt.schema
        || db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok"
    {
        bail!("update_backup_changed");
    }
    let destination = directory.join(format!("restored-profile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&destination)?;
    std::fs::copy(directory.join("jobs.sqlite"), destination.join("jobs.db"))?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(destination.join("jobs.db"))?
        .sync_all()?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    fn fixture() -> (ReleaseConfig, Manifest, SigningKey) {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        (
            ReleaseConfig {
                endpoint: "https://updates.example.org/stable.json".into(),
                artifact_origin: "https://updates.example.org".into(),
                public_key: STANDARD.encode(key.verifying_key().to_bytes()),
                certificate_thumbprint: Some("a".repeat(40)),
                channel: "stable".into(),
            },
            Manifest {
                product: "dev.idmxl.desktop".into(),
                target: "windows-x86_64".into(),
                channel: "stable".into(),
                version: "0.2.0".into(),
                sequence: 10,
                issued: 1000000,
                expires: 2000000,
                url: "https://updates.example.org/setup.exe".into(),
                sha256: "a".repeat(64),
                size: 123,
                notes: "An update".into(),
            },
            key,
        )
    }
    fn signed(m: &Manifest, key: &SigningKey) -> Vec<u8> {
        let payload = serde_json::to_vec(m).unwrap();
        serde_json::to_vec(&Envelope {
            signature: STANDARD.encode(key.sign(&payload).to_bytes()),
            payload: STANDARD.encode(payload),
        })
        .unwrap()
    }
    #[test]
    fn signed_metadata_binds_identity_target_hash_and_freshness() {
        let (config, m, key) = fixture();
        let bytes = signed(&m, &key);
        assert_eq!(
            verify(&config, &bytes, 1500000, &Watermark::default())
                .unwrap()
                .version,
            "0.2.0"
        );
        assert!(verify(&config, &bytes, 2100000, &Watermark::default()).is_err());
        assert!(
            verify(
                &config,
                &signed(&m, &SigningKey::from_bytes(&[8u8; 32])),
                1500000,
                &Watermark::default()
            )
            .is_err()
        );
        for change in 0..6 {
            let mut altered = m.clone();
            match change {
                0 => altered.target = "linux-x86_64".into(),
                1 => altered.product = "other".into(),
                2 => altered.url = "https://attacker.example.org/setup.exe".into(),
                3 => altered.expires = m.issued + (VALIDITY_DAYS + 1) * 86_400_000,
                4 => altered.version = "0.1.0-beta.1".into(),
                _ => altered.sequence = 0,
            };
            assert!(
                verify(
                    &config,
                    &signed(&altered, &key),
                    1500000,
                    &Watermark::default()
                )
                .is_err()
            );
        }
    }
    #[test]
    fn replay_equivocation_and_downgrade_are_rejected() {
        let (config, m, key) = fixture();
        let payload = serde_json::to_vec(&m).unwrap();
        let watermark = Watermark {
            sequence: 10,
            issued: m.issued,
            payload_hash: format!("{:x}", Sha256::digest(payload)),
        };
        assert!(verify(&config, &signed(&m, &key), 1500000, &watermark).is_ok());
        let mut altered = m.clone();
        altered.sequence = 9;
        assert!(verify(&config, &signed(&altered, &key), 1500000, &watermark).is_err());
        altered.sequence = 10;
        altered.notes = "different release under same sequence".into();
        assert!(verify(&config, &signed(&altered, &key), 1500000, &watermark).is_err());
        // The published release may be older than a local build: nothing to offer.
        assert!(newer(&m, "0.1.9").unwrap());
        assert!(!newer(&m, "0.2.0").unwrap());
        assert!(!newer(&m, "0.3.0").unwrap());
    }
    #[test]
    fn the_built_in_release_authority_is_usable() {
        let config = parse_config(AUTHORITY).unwrap();
        assert!(config.endpoint.ends_with("/latest/download/stable.json"));
        let mut broken = config.clone();
        broken.certificate_thumbprint = Some("short".into());
        assert!(validate_config(&broken).is_err());
        broken = config;
        broken.endpoint = broken.endpoint.replace("https:", "http:");
        assert!(validate_config(&broken).is_err());
    }
    #[test]
    fn an_update_puts_the_queue_and_running_downloads_back() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let add = |name: &str| {
            store
                .add(AddJob {
                    url: "https://example.org/file".into(),
                    destination: root.path().join(name),
                    replayable: true,
                    expected_sha256: None,
                })
                .unwrap()
                .id
        };
        let (running, paused) = (add("running.bin"), add("paused.bin"));
        store.request(&paused, "paused").unwrap();
        store.set_queue_running(true).unwrap();
        store
            .db
            .execute(
                "UPDATE jobs SET state='downloading' WHERE id=?1",
                [&running],
            )
            .unwrap();
        assert!(resume(root.path(), Path::new("unused")).unwrap().is_none());

        suspend(root.path(), VERSION).unwrap();
        assert!(!store.queue_running().unwrap());
        assert_eq!(store.requested(&running).unwrap(), "paused");
        let updates = root.path().join("updates");
        std::fs::create_dir_all(updates.join("download-0123")).unwrap();
        for n in 0..5 {
            let copy = updates.join(format!("recovery-{n}"));
            std::fs::create_dir_all(&copy).unwrap();
            std::fs::write(copy.join("recovery.receipt"), b"receipt").unwrap();
        }
        std::fs::create_dir_all(updates.join("recovery-by-hand")).unwrap();

        let outcome = resume(root.path(), Path::new("unused")).unwrap().unwrap();
        assert!(outcome.installed);
        assert!(store.queue_running().unwrap());
        assert_eq!(store.requested(&running).unwrap(), "queued");
        assert_eq!(store.requested(&paused).unwrap(), "paused");
        assert!(!updates.join("download-0123").exists());
        // Three complete copies, and the folder this code did not make.
        assert_eq!(std::fs::read_dir(&updates).unwrap().count(), 4);
        assert!(updates.join("recovery-by-hand").exists());
        assert!(resume(root.path(), Path::new("unused")).unwrap().is_none());

        suspend(root.path(), "99.0.0").unwrap();
        assert!(
            !resume(root.path(), Path::new("unused"))
                .unwrap()
                .unwrap()
                .installed
        );
    }
    #[test]
    fn paired_recovery_preserves_current_profile_and_rejects_changed_backups() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let installed = root.path().join("installed");
        std::fs::create_dir_all(installed.join("media")).unwrap();
        let store = Store::open(&profile).unwrap();
        store
            .add(AddJob {
                url: "https://example.org/file".into(),
                destination: root.path().join("file.bin"),
                replayable: false,
                expected_sha256: None,
            })
            .unwrap();
        for name in [
            "idmxl-desktop.exe",
            "idmxl.exe",
            "media/ffmpeg.exe",
            "media/ffprobe.exe",
        ] {
            std::fs::write(installed.join(name), name).unwrap();
        }
        assert!(snapshot(&profile, &installed).is_err());
        drop(store);
        let backup = snapshot(&profile, &installed).unwrap();
        let current = hash(&profile.join("jobs.db")).unwrap();
        let restored = restore(&backup).unwrap();
        assert_eq!(hash(&profile.join("jobs.db")).unwrap(), current);
        assert_eq!(Store::open(&restored).unwrap().list().unwrap().len(), 1);
        std::fs::write(backup.join("previous/idmxl.exe"), b"tampered").unwrap();
        assert!(restore(&backup).is_err());
    }
}
