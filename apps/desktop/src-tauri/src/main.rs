#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use idmxl_engine::{AddJob, JobPolicy, JobView, Store};
use tauri::Manager;
mod management;
use management::{change_destination, download_location, manage_downloads, retry_job};

fn directory() -> PathBuf {
    std::env::var_os("IDMXL_STATE_DIR")
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|p| PathBuf::from(p).join("IDMXL").into_os_string())
        })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".local/IDMXL"))
}

fn open() -> Result<Store, String> {
    Store::open(&directory()).map_err(|_| "history_unavailable".into())
}

/// One database handle and the last answer, shared by the window's polling and
/// the background checks. Opening a profile is far more work than reading it.
struct Polling {
    store: Option<Store>,
    version: i64,
    computed: std::time::Instant,
    revision: u64,
    jobs: Vec<JobView>,
}
static POLLING: Mutex<Option<Polling>> = Mutex::new(None);
/// An update needs every handle closed and kept closed.
static UPDATING: AtomicBool = AtomicBool::new(false);

fn polling<T>(read: impl FnOnce(&mut Polling) -> Result<T, String>) -> Result<T, String> {
    if UPDATING.load(Ordering::SeqCst) {
        return Err("update_in_progress".into());
    }
    let mut shared = POLLING.lock().unwrap_or_else(PoisonError::into_inner);
    let state = shared.get_or_insert_with(|| Polling {
        store: None,
        version: -1,
        computed: std::time::Instant::now(),
        revision: 0,
        jobs: Vec::new(),
    });
    if state.store.is_none() {
        state.store = Some(open()?);
        state.version = -1;
    }
    let result = read(state);
    if result.is_err() {
        // Start clean next time instead of repeating a broken handle's error.
        state.store = None;
    }
    result
}

fn stop_polling() {
    UPDATING.store(true, Ordering::SeqCst);
    if let Some(state) = &mut *POLLING.lock().unwrap_or_else(PoisonError::into_inner) {
        state.store = None;
    }
}

/// Everything the window redraws from. The list is omitted when nothing changed
/// since the revision it already has.
#[tauri::command]
async fn downloads_snapshot(known: Option<u64>) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        polling(|state| {
            let store = state.store.as_ref().ok_or("history_unavailable")?;
            let failed = |_| "history_unavailable".to_owned();
            store.recover_active().map_err(failed)?;
            let version = store.data_version().map_err(failed)?;
            // Some answers depend on the clock or on files, not on the database.
            if version != state.version
                || state.computed.elapsed() >= std::time::Duration::from_secs(5)
            {
                let jobs = store.desktop_jobs().map_err(failed)?;
                let changed = state.revision == 0
                    || serde_json::to_string(&jobs).ok() != serde_json::to_string(&state.jobs).ok();
                if changed {
                    state.jobs = jobs;
                    state.revision += 1;
                }
                state.version = version;
                state.computed = std::time::Instant::now();
            }
            let jobs = (known != Some(state.revision)).then_some(&state.jobs);
            Ok(serde_json::json!({
                "revision":state.revision,
                "jobs":jobs,
                "running":queue_active(store)?,
                "speed_limit":store.global_speed_limit().map_err(failed)?.to_string(),
                "active_downloads":store.active_downloads().map_err(failed)?,
            }))
        })
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

fn queue_active(store: &Store) -> Result<bool, String> {
    if !store.queue_running().map_err(|_| "operation_failed")? {
        return Ok(false);
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.directory.join("scheduler.lock"))
        .map_err(|_| "operation_failed")?;
    Ok(fs2::FileExt::try_lock_exclusive(&lock).is_err())
}

#[tauri::command]
async fn torrent_request(request: serde_json::Value) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // The window polls this. It must not wake the worker an update has just stopped.
        if UPDATING.load(Ordering::SeqCst) {
            return Err("update_in_progress".into());
        }
        let store = open()?;
        let result = idmxl_engine::torrent::request(&store.directory, &engine_binary()?, &request)
            .map_err(|e| e.to_string())?;
        if request["kind"] == "confirm"
            && let (Some(id), Some(folder)) = (request["id"].as_str(), request["folder"].as_str())
        {
            let _ =
                store.remember_destination(id, &std::path::Path::new(folder).join("torrent-files"));
        }
        Ok(result)
    })
    .await
    .map_err(|_| "torrent_operation_failed".to_owned())?
}

#[tauri::command]
async fn add_job(
    url: String,
    destination: String,
    replayable: bool,
    expected_sha256: Option<String>,
) -> Result<JobView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        let job = store
            .add(AddJob {
                url,
                destination: destination.into(),
                replayable,
                expected_sha256,
            })
            .map_err(|e| e.to_string())?;
        store
            .remember_destination(&job.id, std::path::Path::new(&job.destination))
            .map_err(|e| e.to_string())?;
        Ok(job)
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn start_job(id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        idmxl_engine::application::control_download(&open()?, &engine_binary()?, &id, "start")
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn control_job(id: String, action: String) -> Result<JobView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        if store.is_browser_transfer(&id).map_err(|e| e.to_string())? {
            return store
                .browser_control(
                    &id,
                    match action.as_str() {
                        "paused" => "pause",
                        "queued" => "resume",
                        "canceled" => "cancel",
                        _ => return Err("invalid_control_action".into()),
                    },
                )
                .map_err(|e| e.to_string());
        }
        store.request(&id, &action).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn set_policy(id: String, policy: JobPolicy) -> Result<JobView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        open()?.set_policy(&id, &policy).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

fn engine_binary() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    let executable =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/idmxl.exe");
    #[cfg(not(debug_assertions))]
    let executable = std::env::current_exe()
        .map_err(|_| "engine_binary_missing")?
        .parent()
        .ok_or("engine_binary_missing")?
        .join("idmxl.exe");
    if !executable.is_file() {
        return Err("engine_binary_missing".into());
    }
    Ok(executable)
}

#[tauri::command]
async fn workflow_settings() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let store = open()?;
        Ok(
            serde_json::json!({"folders":store.folder_settings().map_err(|_|"operation_failed")?,
            "default_rules":idmxl_engine::workflows::default_folder_rules()}),
        )
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn save_folder_settings(
    settings: idmxl_engine::FolderSettings,
) -> Result<idmxl_engine::FolderSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        open()?
            .set_folder_settings(&settings)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn add_links(batch: idmxl_engine::LinkBatch) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        let results = store.add_links(batch).map_err(|e| e.to_string())?;
        for result in &results {
            if result.status == "queued"
                && let Some(job) = &result.job
            {
                store
                    .remember_destination(&job.id, std::path::Path::new(&job.destination))
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(serde_json::json!({"results":results}))
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn get_queue_window(queue_name: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        Ok(
            serde_json::json!({"window":store.queue_window(&queue_name).map_err(|e|e.to_string())?,
            "open_now":store.queue_open(&queue_name).map_err(|e|e.to_string())?}),
        )
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn save_queue_window(
    queue_name: String,
    window: Option<idmxl_engine::QueueWindow>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        open()?
            .set_queue_window(&queue_name, window.as_ref())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn queue_control(
    running: bool,
    speed_limit: Option<String>,
    active_downloads: Option<usize>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        if let Some(count) = active_downloads {
            store
                .set_active_downloads(count)
                .map_err(|e| e.to_string())?;
        }
        if let Some(limit) = speed_limit {
            store
                .set_global_speed_limit(limit.parse().map_err(|_| "invalid_speed_limit")?)
                .map_err(|_| "invalid_speed_limit")?;
        }
        if !running {
            return store
                .set_queue_running(false)
                .map_err(|_| "operation_failed".into());
        }
        store
            .set_queue_running(true)
            .map_err(|_| "operation_failed")?;
        idmxl_engine::application::ensure_queue_worker(&store, &engine_binary()?)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn reveal_job(id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        if store.is_browser_transfer(&id).map_err(|e| e.to_string())? {
            return store
                .browser_control(&id, "show")
                .map(|_| ())
                .map_err(|e| e.to_string());
        }
        let job = store.get(&id).map_err(|_| "job_not_found")?;
        if job.state != "completed" || !job.destination.is_file() {
            return Err("file_unavailable".into());
        }
        let path = job.destination.to_string_lossy();
        let path = if let Some(unc) = path.strip_prefix("\\\\?\\UNC\\") {
            format!("\\\\{unc}")
        } else {
            path.strip_prefix("\\\\?\\").unwrap_or(&path).to_owned()
        };
        Command::new("explorer.exe")
            .arg("/select,")
            .arg(path)
            .spawn()
            .map_err(|_| "reveal_failed")?;
        Ok(())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
fn capabilities() -> serde_json::Value {
    idmxl_engine::capabilities()
}

#[tauri::command]
async fn check_updates() -> Result<idmxl_engine::updates::UpdateView, String> {
    tauri::async_runtime::spawn_blocking(|| {
        idmxl_engine::updates::check(&directory()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
/// What the last update did, kept for the window that opens after it.
static UPDATE_OUTCOME: Mutex<Option<idmxl_engine::updates::UpdateOutcome>> = Mutex::new(None);

#[tauri::command]
fn update_outcome() -> Option<idmxl_engine::updates::UpdateOutcome> {
    UPDATE_OUTCOME
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
}
#[tauri::command]
async fn update_progress() -> Result<Option<idmxl_engine::updates::UpdateProgress>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        idmxl_engine::updates::progress(&directory()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
/// Downloads keep running while the installer is fetched and checked.
#[tauri::command]
async fn download_update(version: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        idmxl_engine::updates::download(&directory(), &version)
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
#[tauri::command]
async fn install_update(app: tauri::AppHandle, version: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let installed = std::env::current_exe()
            .map_err(|_| "operation_failed")?
            .parent()
            .ok_or("operation_failed")?
            .to_path_buf();
        // A portable copy or a developer build has nothing for an installer to replace.
        if !installed.join("uninstall.exe").is_file() {
            return Err("update_needs_installed_app".into());
        }
        let profile = directory();
        // Already here after download_update; this confirms it has not changed.
        let installer =
            idmxl_engine::updates::download(&profile, &version).map_err(|e| e.to_string())?;
        // Reopen for business unless the installer really takes over below.
        struct Resume;
        impl Drop for Resume {
            fn drop(&mut self) {
                UPDATING.store(false, Ordering::SeqCst);
                if let Ok(engine) = engine_binary() {
                    let _ = idmxl_engine::updates::resume(&directory(), &engine);
                }
            }
        }
        stop_polling();
        let resume = Resume;
        idmxl_engine::updates::suspend(&profile, &version).map_err(|_| "operation_failed")?;
        // Torrents save their progress and come back with the app.
        let _ = idmxl_engine::torrent::request(
            &profile,
            &engine_binary()?,
            &serde_json::json!({"kind":"shutdown"}),
        );
        let started = std::time::Instant::now();
        let recovery = loop {
            match idmxl_engine::updates::snapshot(&profile, &installed) {
                Ok(path) => break path,
                Err(e)
                    if e.to_string() == "update_requires_idle_app"
                        && started.elapsed().as_secs() < 20 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(100))
                }
                Err(e) => return Err(e.to_string()),
            }
        };
        let script = recovery.join("install-update.ps1");
        std::fs::write(
            &script,
            include_bytes!("../../../../scripts/install-update.ps1"),
        )
        .map_err(|_| "operation_failed")?;
        let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or("operation_failed")?)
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
            .arg(script)
            .arg("-Installer")
            .arg(installer.path)
            .arg("-InstalledDirectory")
            .arg(installed)
            .arg("-RecoveryDirectory")
            .arg(recovery)
            .arg("-Sha256")
            .arg(installer.sha256)
            .arg("-Version")
            .arg(version)
            .arg("-ParentProcessId")
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(thumbprint) = installer.certificate_thumbprint {
            command.arg("-Thumbprint").arg(thumbprint);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        command.spawn().map_err(|_| "update_launch_failed")?;
        std::mem::forget(resume);
        app.exit(0);
        Ok(())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
#[tauri::command]
async fn inspect_media(url: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let inspection = open()?
            .inspect_media(&url, false, None)
            .map_err(|e| e.to_string())?;
        serde_json::to_value(inspection).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
#[tauri::command]
async fn add_media(request: idmxl_engine::media::MediaRequest) -> Result<JobView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = open()?;
        let job = store.add_media(request, false).map_err(|e| e.to_string())?;
        store
            .remember_destination(&job.id, std::path::Path::new(&job.destination))
            .map_err(|e| e.to_string())?;
        Ok(job)
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
#[tauri::command]
async fn media_details(id: String) -> Result<Option<serde_json::Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        open()?.media_details(&id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}

#[tauri::command]
async fn refresh_source(id: String, url: String) -> Result<JobView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        open()?.refresh_source(&id, &url).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "operation_failed".to_owned())?
}
#[tauri::command]
fn quit_interface(app: tauri::AppHandle) {
    app.exit(0);
}
#[tauri::command]
fn completion_settings(enabled: Option<bool>) -> Result<serde_json::Value, String> {
    let store = open()?;
    if let Some(value) = enabled {
        store
            .set_completion_notifications(value)
            .map_err(|_| "operation_failed")?;
    }
    Ok(
        serde_json::json!({"notify":store.completion_notifications().map_err(|_|"operation_failed")?}),
    )
}
fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn watch_application_events(app: tauri::AppHandle) {
    use tauri_plugin_notification::NotificationExt;
    std::thread::spawn(move || {
        let path = directory();
        let Ok(lock) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.join("completion.lock"))
        else {
            return;
        };
        if fs2::FileExt::try_lock_exclusive(&lock).is_err() {
            return;
        }
        let mut shown = open()
            .and_then(|s| s.interface_show_request().map_err(|e| e.to_string()))
            .ok()
            .flatten();
        loop {
            // Read first: an idle second costs three small queries on an open handle.
            let state = polling(|state| {
                let store = state.store.as_ref().ok_or("history_unavailable")?;
                let failed = |_| "history_unavailable".to_owned();
                Ok((
                    store.interface_show_request().map_err(failed)?,
                    store.queue_running().map_err(failed)? && !queue_active(store)?,
                    store.has_pending_completions().map_err(failed)?,
                ))
            });
            let Ok((request, restart_queue, completions)) = state else {
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            };
            if request != shown {
                shown = request;
                show_main(&app);
            }
            if restart_queue && let Ok(store) = open() {
                // Recover a worker that exited while a newer capture was enabling
                // the queue. This does not change the saved pause/run preference.
                if store.queue_running().unwrap_or(false)
                    && let Ok(executable) = engine_binary()
                {
                    let _ = idmxl_engine::application::ensure_queue_worker(&store, &executable);
                }
            }
            if completions
                && let Ok(store) = open()
                && let Ok(jobs) = store.pending_completions()
            {
                let notify = store.completion_notifications().unwrap_or(false);
                for job in jobs {
                    if notify {
                        // Fixed text keeps download names and source secrets out of lock-screen notifications.
                        let _ = app
                            .notification()
                            .builder()
                            .title("Download complete")
                            .body("Your file is ready in IDMXL.")
                            .show();
                    }
                    let _ = store.acknowledge_completion(&job.id);
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

fn main() {
    // Windows file/protocol associations only forward a source, never commands.
    for source in std::env::args()
        .skip(1)
        .filter(|s| s.starts_with("magnet:?") || s.to_ascii_lowercase().ends_with(".torrent"))
    {
        if let Ok(engine) = engine_binary() {
            let _ = idmxl_engine::torrent::request(
                &directory(),
                &engine,
                &serde_json::json!({"kind":"inspect","source":source}),
            );
        }
    }
    let Ok(store) = open() else {
        return;
    };
    let Ok(Some(interface_lease)) = idmxl_engine::application::claim_interface(&store) else {
        return;
    };
    drop(store);
    // After an update, or one that was cut short: continue what it had paused.
    if let Ok(engine) = engine_binary()
        && let Ok(outcome) = idmxl_engine::updates::resume(&directory(), &engine)
    {
        *UPDATE_OUTCOME
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = outcome;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            app.manage(interface_lease);
            use tauri::{
                menu::{Menu, MenuItem},
                tray::TrayIconBuilder,
            };
            let show = MenuItem::with_id(app, "show", "Show IDMXL", true, None::<&str>)?;
            let pause =
                MenuItem::with_id(app, "pause", "Pause download queue", true, None::<&str>)?;
            let exit = MenuItem::with_id(
                app,
                "exit",
                "Exit interface (keep downloads running)",
                true,
                None::<&str>,
            )?;
            let menu = Menu::with_items(app, &[&show, &pause, &exit])?;
            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("IDMXL — background downloads")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        show_main(app);
                    }
                    "pause" => {
                        if let Ok(store) = open() {
                            let _ = store.set_queue_running(false);
                        }
                    }
                    "exit" => app.exit(0),
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            let _ = open();
            watch_application_events(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.hide().is_ok()
            {
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            downloads_snapshot,
            torrent_request,
            add_job,
            start_job,
            control_job,
            set_policy,
            queue_control,
            reveal_job,
            capabilities,
            workflow_settings,
            save_folder_settings,
            add_links,
            get_queue_window,
            save_queue_window,
            inspect_media,
            add_media,
            media_details,
            check_updates,
            update_progress,
            download_update,
            install_update,
            update_outcome,
            refresh_source,
            completion_settings,
            quit_interface,
            download_location,
            change_destination,
            retry_job,
            manage_downloads
        ])
        .run(tauri::generate_context!())
        .expect("IDMXL desktop runtime failed");
}
