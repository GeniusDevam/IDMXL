//! Local application activation. Browser input never chooses executables or arguments.
use crate::Store;
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn lock(store: &Store, name: &str) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.directory.join(name))?)
}

fn contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

impl Store {
    pub fn request_interface_show(&self) -> Result<()> {
        self.db.execute("INSERT INTO settings VALUES('interface_show',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [uuid::Uuid::new_v4().to_string()])?;
        Ok(())
    }

    pub fn interface_show_request(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT value FROM settings WHERE key='interface_show'",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }
}

/// Keep this lease alive for the interface's lifetime. A second launch asks the
/// existing instance to show itself instead of creating another tray/window.
pub fn claim_interface(store: &Store) -> Result<Option<File>> {
    let lease = lock(store, "interface.lock")?;
    match fs2::FileExt::try_lock_exclusive(&lease) {
        Ok(()) => Ok(Some(lease)),
        Err(error) if contended(&error) => {
            store.request_interface_show()?;
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn background(command: &mut Command) -> std::io::Result<std::process::Child> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::Foundation::{
            HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
        };
        // Native-messaging pipes can be inheritable even though the child uses
        // NUL for its own stdio. Do not let a long-lived worker keep those pipes
        // open after the host exits (which would stall Chrome's acknowledgement).
        for handle in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            if !handle.is_null()
                && handle != INVALID_HANDLE_VALUE
                && unsafe { SetHandleInformation(handle.cast(), HANDLE_FLAG_INHERIT, 0) } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        // Leave a browser/native-host job when permitted. Some launchers do not
        // permit breakaway; retry the ordinary hidden launch only in that case.
        command.creation_flags(0x08000000 | 0x01000000);
        match command.spawn() {
            Err(error) if error.raw_os_error() == Some(5) => {
                command.creation_flags(0x08000000);
                command.spawn()
            }
            result => result,
        }
    }
    #[cfg(not(windows))]
    command.spawn()
}

/// Shared desktop/extension controls. Browser records always use their owner;
/// native jobs launch only the fixed companion executable with typed arguments.
pub fn control_download(store: &Store, executable: &Path, id: &str, action: &str) -> Result<()> {
    uuid::Uuid::parse_str(id).context("invalid_request_id")?;
    if store.is_browser_transfer(id)? {
        store.browser_control(
            id,
            match action {
                "start" | "retry" => "resume",
                "pause" => "pause",
                "cancel" => "cancel",
                "delete" => "delete",
                _ => bail!("invalid_control_action"),
            },
        )?;
        return Ok(());
    }
    match action {
        "pause" => {
            store.request(id, "paused")?;
            return Ok(());
        }
        "cancel" => {
            store.request(id, "canceled")?;
            return Ok(());
        }
        "delete" => {
            store.delete_download_file(id, true)?;
            return Ok(());
        }
        "start" | "retry" => {}
        _ => bail!("invalid_control_action"),
    }
    let engine = crate::Engine::new(Store::open(&store.directory)?);
    engine.reconcile()?;
    if action == "retry" {
        store.retry_now(id)?;
    }
    let job = store.view(id)?;
    if ["completed", "canceled"].contains(&job.state.as_str()) {
        bail!("job_not_runnable");
    }
    // Other downloads keep running; only this one must not already have an owner.
    // An interrupted publication is finished by starting it, so it is not "busy".
    if ["downloading", "pausing", "verifying"].contains(&job.state.as_str()) {
        bail!("engine_busy");
    }
    let mut command = Command::new(executable);
    command
        .arg("--state-dir")
        .arg(&store.directory)
        .arg("run")
        .arg(id)
        .arg("--connections")
        .arg(job.policy.connections.to_string())
        .arg("--retries")
        .arg(job.policy.retries.to_string())
        .arg("--recovery-timeout-seconds")
        .arg(job.policy.recovery_timeout_seconds.to_string())
        .arg("--speed-limit")
        .arg(job.policy.speed_limit.to_string());
    if job.policy.adaptive {
        command.arg("--adaptive");
    }
    let mut child = background(&mut command).context("engine_launch_failed")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Start one persistent worker per profile. Paused/failed jobs remain excluded,
/// and the scheduler still applies queue hours, deadlines and speed limits.
pub fn ensure_queue_worker(store: &Store, executable: &Path) -> Result<()> {
    let startup = lock(store, "scheduler-start.lock")?;
    fs2::FileExt::lock_exclusive(&startup)?;
    if !store.queue_running()? {
        bail!("queue_paused");
    }
    let scheduler = lock(store, "scheduler.lock")?;
    match fs2::FileExt::try_lock_exclusive(&scheduler) {
        Err(error) if contended(&error) => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(()) => drop(scheduler),
    }
    let mut command = Command::new(executable);
    let startup_id = uuid::Uuid::new_v4();
    let ready_path = store.directory.join(format!(".worker-ready-{startup_id}"));
    command
        .arg("--state-dir")
        .arg(&store.directory)
        .args(["queue-run", "--watch", "--startup-id"])
        .arg(startup_id.to_string());
    let mut child = background(&mut command).context("engine_launch_failed")?;
    let started = Instant::now();
    loop {
        if ready_path.is_file() {
            std::fs::remove_file(&ready_path)?;
            break;
        }
        if child.try_wait()?.is_some() {
            bail!("engine_launch_failed");
        }
        if started.elapsed() > Duration::from_secs(5) {
            bail!("engine_start_timeout");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct BrowserActivation {
    pub queue_started: bool,
    pub desktop_requested: bool,
}

pub fn open_interface(store: &Store, executable: &Path) -> Result<bool> {
    let desktop = executable
        .parent()
        .context("desktop_binary_missing")?
        .join(if cfg!(windows) {
            "idmxl-desktop.exe"
        } else {
            "idmxl-desktop"
        });
    if !desktop.is_file() {
        return Ok(false);
    }
    let mut command = Command::new(desktop);
    command.env("IDMXL_STATE_DIR", &store.directory);
    let mut child = background(&mut command).context("desktop_launch_failed")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(true)
}

/// Retry missing launch effects after a lost acknowledgement. Successful launch
/// effects are journaled so duplicate commits cannot undo a later manual pause.
pub fn activate_capture(
    store: &Store,
    request_id: &str,
    executable: &Path,
) -> Result<BrowserActivation> {
    let activation_lock = lock(store, "browser-activation.lock")?;
    fs2::FileExt::lock_exclusive(&activation_lock)?;
    if store.capture_status(request_id)?.phase != "committed" {
        bail!("handoff_not_ready");
    }
    let key = format!("capture_activation:{request_id}");
    activate_handoff(store, executable, &key)
}

/// Explicit media confirmation starts the queue once. A duplicate acknowledgement
/// must not undo a subsequent user pause, just as with file capture.
pub fn activate_media(
    store: &Store,
    request_id: &str,
    executable: &Path,
) -> Result<BrowserActivation> {
    uuid::Uuid::parse_str(request_id).context("invalid_request_id")?;
    let activation_lock = lock(store, "browser-activation.lock")?;
    fs2::FileExt::lock_exclusive(&activation_lock)?;
    let job = store
        .handoff_job(request_id)?
        .context("handoff_not_found")?;
    if !store.is_media(&job.id)? {
        bail!("handoff_not_ready");
    }
    let key = format!("media_activation:{request_id}");
    let initialized: bool = store.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
        [&key],
        |r| r.get(0),
    )?;
    if !initialized {
        let tx = store.write_transaction()?;
        tx.execute(
            "UPDATE settings SET value='true' WHERE key='queue_running'",
            [],
        )?;
        tx.execute(
            "INSERT INTO settings VALUES(?1,?2)",
            params![key, serde_json::to_string(&BrowserActivation::default())?],
        )?;
        tx.commit()?;
    }
    activate_handoff(store, executable, &key)
}

fn activate_handoff(store: &Store, executable: &Path, key: &str) -> Result<BrowserActivation> {
    let saved: Option<String> = store
        .db
        .query_row("SELECT value FROM settings WHERE key=?1", [&key], |r| {
            r.get(0)
        })
        .optional()?;
    let mut activation: BrowserActivation = saved
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    if !activation.queue_started && store.queue_running()? {
        activation.queue_started = ensure_queue_worker(store, executable).is_ok();
    }
    if !activation.desktop_requested {
        activation.desktop_requested = open_interface(store, executable).unwrap_or(false);
    }
    store.db.execute(
        "INSERT INTO settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, serde_json::to_string(&activation)?],
    )?;
    Ok(activation)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn media_confirmation_starts_queue_once_and_duplicate_preserves_manual_pause() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let job = store
            .add_handoff(
                crate::AddJob {
                    url: "https://example.org/video.mp4".into(),
                    destination: root.path().join("video.mp4"),
                    replayable: false,
                    expected_sha256: None,
                },
                &id,
            )
            .unwrap();
        // A committed media plan, with the scheduler already running in this fixture.
        store
            .db
            .execute(
                "INSERT INTO media_jobs VALUES(?1,?2)",
                params![job.id, b"{}".as_slice()],
            )
            .unwrap();
        let scheduler = lock(&store, "scheduler.lock").unwrap();
        fs2::FileExt::lock_exclusive(&scheduler).unwrap();
        let missing_executable = root.path().join("not-installed.exe");
        assert!(!store.queue_running().unwrap());
        assert!(
            activate_media(&store, &id, &missing_executable)
                .unwrap()
                .queue_started
        );
        assert!(store.queue_running().unwrap());
        store.set_queue_running(false).unwrap();
        store.request(&job.id, "paused").unwrap();
        activate_media(&store, &id, &missing_executable).unwrap();
        assert!(!store.queue_running().unwrap());
        assert_eq!(store.view(&job.id).unwrap().state, "paused");
        assert!(
            activate_media(
                &store,
                &uuid::Uuid::new_v4().to_string(),
                &missing_executable
            )
            .is_err()
        );
    }
    #[test]
    fn interface_lease_reuses_one_window_and_is_scoped_to_the_profile() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let lease = claim_interface(&store).unwrap().unwrap();
        assert!(store.interface_show_request().unwrap().is_none());
        assert!(claim_interface(&store).unwrap().is_none());
        let first = store.interface_show_request().unwrap();
        assert!(first.is_some());
        assert!(claim_interface(&store).unwrap().is_none());
        assert_ne!(store.interface_show_request().unwrap(), first);
        let other = tempfile::tempdir().unwrap();
        assert!(
            claim_interface(&Store::open(other.path()).unwrap())
                .unwrap()
                .is_some()
        );
        drop(lease);
        assert!(claim_interface(&store).unwrap().is_some());
    }
}
