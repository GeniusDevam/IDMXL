use anyhow::{Context, Result, bail};
use idmxl_engine::{AddJob, Store};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    path::PathBuf,
};

const MAX_FRAME: usize = 256 * 1024;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    allowed_origin: String,
    state_dir: PathBuf,
    download_dir: PathBuf,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    kind: String,
    request_id: String,
    url: Option<String>,
    filename: Option<String>,
    etag: Option<String>,
    total: Option<String>,
    browser_cancelled: Option<bool>,
    selection: Option<String>,
    audio_selection: Option<String>,
    container: Option<String>,
    audio_only: Option<bool>,
    client_id: Option<String>,
    reports: Option<Vec<idmxl_engine::browser::BrowserReport>>,
    acknowledgements: Option<Vec<idmxl_engine::browser::BrowserAck>>,
    confirm_destination: Option<bool>,
    job_id: Option<String>,
    action: Option<String>,
    context: Option<idmxl_engine::request_context::RequestContext>,
    source_kind: Option<String>,
}

fn safe_name(name: Option<&str>) -> String {
    let text: String = name
        .unwrap_or("download.bin")
        .chars()
        .take(100)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let text = text.trim_matches('.');
    if text.is_empty() {
        "download.bin".into()
    } else {
        text.into()
    }
}

fn chosen_destination(
    store: &Store,
    id: &str,
    name: &str,
    directory: &std::path::Path,
    confirm: bool,
) -> Result<PathBuf> {
    if store.location_declined(id)? {
        bail!("user_cancelled");
    }
    if let Some(job) = store.handoff_job(id)? {
        return Ok(job.destination.into());
    }
    if !confirm {
        return Ok(directory.join(format!("{id}-{name}")));
    }
    let default = store.suggested_directory(directory)?.join(name);
    match idmxl_engine::management::choose_download_path(&default)? {
        Some(path) => Ok(path),
        None => {
            store.decline_location(id)?;
            bail!("user_cancelled");
        }
    }
}

fn read_frame(input: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut size = [0u8; 4];
    match input.read(&mut size[..1])? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!(),
    }
    input
        .read_exact(&mut size[1..])
        .context("truncated_frame")?;
    let size = u32::from_ne_bytes(size) as usize;
    if size == 0 || size > MAX_FRAME {
        bail!("invalid_frame_size");
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).context("truncated_frame")?;
    Ok(Some(bytes))
}

pub fn serve(origin: &str) -> Result<()> {
    let config_path = std::env::var_os("IDMXL_HOST_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
                .join("IDMXL/browser-host.json")
        });
    let data = std::fs::read(config_path).context("host_not_configured")?;
    if data.len() > 16384 {
        bail!("invalid_host_configuration");
    }
    let config: Config = serde_json::from_slice(&data).context("invalid_host_configuration")?;
    if !origin.starts_with("chrome-extension://")
        || !origin.ends_with('/')
        || origin != config.allowed_origin
    {
        bail!("origin_not_allowed");
    }
    let directory = config
        .download_dir
        .canonicalize()
        .context("download_directory_missing")?;
    if !directory.is_dir() || idmxl_engine::platform::is_reparse(&directory)? {
        bail!("invalid_download_directory");
    }
    let store = Store::open(&config.state_dir)?;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    while let Some(frame) = read_frame(&mut input)? {
        let result = (|| -> Result<serde_json::Value> {
            let request: Request = serde_json::from_slice(&frame).context("invalid_message")?;
            if !(request.version == 1 && request.kind == "enqueue"
                || request.version == 2
                    && matches!(
                        request.kind.as_str(),
                        "prepare" | "status" | "commit" | "abort"
                    )
                || request.version == 3
                    && matches!(request.kind.as_str(), "media_inspect" | "media_enqueue")
                || request.version == 4 && request.kind == "browser_sync"
                || request.version == 5 && matches!(request.kind.as_str(), "jobs" | "control")
                || request.version == 6
                    && matches!(
                        request.kind.as_str(),
                        "prepare" | "status" | "commit" | "abort"
                    )
                || request.version == 7 && request.kind == "torrent_inspect"
                || request.version == 8
                    && matches!(request.kind.as_str(), "media_inspect" | "media_enqueue"))
            {
                bail!("unsupported_message");
            }
            let id = uuid::Uuid::parse_str(&request.request_id).context("invalid_request_id")?;
            if request.version != 8 && request.source_kind.is_some() {
                bail!("invalid_message");
            }
            if request.version == 7 {
                let source = request.url.as_deref().context("invalid_message")?;
                let executable = std::env::current_exe()?;
                let job = idmxl_engine::torrent::inspect_browser(
                    &store.directory,
                    &executable,
                    source,
                    request.context.as_ref(),
                )?;
                let opened =
                    idmxl_engine::application::open_interface(&store, &executable).unwrap_or(false);
                return Ok(
                    serde_json::json!({"version":7,"accepted":true,"request_id":id.to_string(),"job_id":job["id"],"desktop_requested":opened}),
                );
            }
            if request.version != 6 && request.context.is_some() {
                bail!("invalid_message");
            }
            if request.version == 5 {
                if request.url.is_some()
                    || request.filename.is_some()
                    || request.etag.is_some()
                    || request.total.is_some()
                    || request.browser_cancelled.is_some()
                    || request.selection.is_some()
                    || request.audio_selection.is_some()
                    || request.container.is_some()
                    || request.audio_only.is_some()
                    || request.client_id.is_some()
                    || request.reports.is_some()
                    || request.acknowledgements.is_some()
                    || request.confirm_destination.is_some()
                {
                    bail!("invalid_message");
                }
                if request.kind == "control" {
                    let job = request.job_id.context("invalid_message")?;
                    let action = request.action.context("invalid_message")?;
                    if !["start", "pause", "cancel", "retry"].contains(&action.as_str()) {
                        bail!("invalid_message");
                    }
                    if let Some(torrent_id) = job.strip_prefix("torrent:") {
                        idmxl_engine::torrent::request(
                            &store.directory,
                            &std::env::current_exe()?,
                            &serde_json::json!({"kind":"control","id":torrent_id,"action":action}),
                        )?;
                    } else {
                        idmxl_engine::application::control_download(
                            &store,
                            &std::env::current_exe()?,
                            &job,
                            &action,
                        )?;
                    }
                } else if request.job_id.is_some() || request.action.is_some() {
                    bail!("invalid_message");
                }
                let mut jobs:Vec<_>=store.desktop_jobs()?.into_iter().filter(|j|!["completed","canceled"].contains(&j.state.as_str())).take(100).map(|j|
                    serde_json::json!({"id":j.id,"name":j.name,"state":j.state,"mode":j.mode,"received_bytes":j.received_bytes,"total_bytes":j.total_bytes,"speed_bytes_per_second":j.speed_bytes_per_second,"can_resume":j.mode!="browser"||j.replayable,"retry_not_before":j.retry_not_before,"last_http_status":j.last_http_status,"recovery_attempts":j.recovery_attempts})).collect();
                if store.directory.join("torrent/torrents.db").is_file()
                    && let Ok(snapshot) = idmxl_engine::torrent::request(
                        &store.directory,
                        &std::env::current_exe()?,
                        &serde_json::json!({"kind":"list"}),
                    )
                {
                    for j in snapshot["jobs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|j| {
                            !["completed", "canceled", "selecting"]
                                .contains(&j["state"].as_str().unwrap_or(""))
                        })
                    {
                        if jobs.len() >= 100 {
                            break;
                        }
                        jobs.push(serde_json::json!({"id":format!("torrent:{}",j["id"].as_str().unwrap_or("")),"name":j["name"],"state":j["state"],"mode":"torrent","received_bytes":j["received_bytes"],"total_bytes":j["total_bytes"],"speed_bytes_per_second":j["download_speed"],"can_resume":true}));
                    }
                }
                return Ok(
                    serde_json::json!({"version":5,"accepted":true,"request_id":id.to_string(),"jobs":jobs}),
                );
            }
            if request.job_id.is_some() || request.action.is_some() {
                bail!("invalid_message");
            }
            if request.version == 4 {
                if request.confirm_destination.is_some() {
                    bail!("invalid_message");
                }
                if request.url.is_some()
                    || request.filename.is_some()
                    || request.etag.is_some()
                    || request.total.is_some()
                    || request.browser_cancelled.is_some()
                    || request.selection.is_some()
                    || request.audio_selection.is_some()
                    || request.container.is_some()
                    || request.audio_only.is_some()
                {
                    bail!("invalid_message");
                }
                let client = request.client_id.context("invalid_message")?;
                let commands = store.browser_sync(
                    &client,
                    &request.reports.context("invalid_message")?,
                    &request.acknowledgements.context("invalid_message")?,
                )?;
                let opened = if store.browser_needs_interface(&client)? {
                    std::env::current_exe().ok().is_some_and(|executable| {
                        idmxl_engine::application::open_interface(&store, &executable)
                            .unwrap_or(false)
                    })
                } else {
                    false
                };
                if opened {
                    store.browser_interface_requested(&client)?;
                }
                return Ok(
                    serde_json::json!({"version":4,"accepted":true,"request_id":id.to_string(),"client_id":client,"commands":commands,"desktop_requested":opened}),
                );
            }
            if request.client_id.is_some()
                || request.reports.is_some()
                || request.acknowledgements.is_some()
            {
                bail!("invalid_message");
            }
            if request.version == 3 || request.version == 8 {
                if request.etag.is_some()
                    || request.total.is_some()
                    || request.browser_cancelled.is_some()
                {
                    bail!("invalid_message");
                }
                let url = request.url.context("invalid_message")?;
                if request.kind == "media_inspect" {
                    let inspection =
                        store.inspect_media(&url, true, request.source_kind.as_deref())?;
                    return Ok(
                        serde_json::json!({"version":request.version,"accepted":true,"request_id":id.to_string(),"inspection":inspection}),
                    );
                }
                let container = request.container.context("invalid_message")?;
                if !["mp4", "mkv", "webm", "mov", "m4a", "mp3", "wav", "ogg"]
                    .contains(&container.as_str())
                {
                    bail!("invalid_message");
                }
                let name = format!(
                    "{id}-{}.{}",
                    safe_name(request.filename.as_deref()),
                    container
                );
                let destination = chosen_destination(
                    &store,
                    &id.to_string(),
                    &format!("{}.{}", safe_name(request.filename.as_deref()), container),
                    &directory,
                    request.confirm_destination == Some(true),
                )?;
                let job = store.add_media_handoff(
                    idmxl_engine::media::MediaRequest {
                        url,
                        source_kind: request.source_kind,
                        selection: request.selection.context("invalid_message")?,
                        audio_selection: request.audio_selection,
                        audio_url: None,
                        destination: if request.confirm_destination == Some(true) {
                            destination.clone()
                        } else {
                            directory.join(name)
                        },
                        container,
                        audio_only: request.audio_only.unwrap_or(false),
                    },
                    &id.to_string(),
                )?;
                if request.confirm_destination == Some(true) {
                    store.remember_destination(&id.to_string(), &destination)?;
                }
                let activation = if request.version == 8 {
                    std::env::current_exe().ok().and_then(|exe| {
                        idmxl_engine::application::activate_media(&store, &id.to_string(), &exe)
                            .ok()
                    })
                } else {
                    None
                };
                return Ok(
                    serde_json::json!({"version":request.version,"accepted":true,"request_id":id.to_string(),"job_id":job.id,"activation":activation}),
                );
            }
            if request.selection.is_some()
                || request.audio_selection.is_some()
                || request.container.is_some()
                || request.audio_only.is_some()
            {
                bail!("invalid_message");
            }
            if request.version == 2 || request.version == 6 {
                let status = match request.kind.as_str() {
                    "prepare" => {
                        // A repeated request already has its answer; only a new one
                        // that will wait for the user gains from starting early.
                        let early = if request.version == 6
                            && request.confirm_destination == Some(true)
                            && store.handoff_job(&id.to_string())?.is_none()
                            && !store.location_declined(&id.to_string())?
                        {
                            Some(idmxl_engine::request_context::EarlyProbe::start(
                                request.url.as_deref().context("invalid_message")?,
                                request.context.as_ref().context("invalid_message")?,
                            )?)
                        } else {
                            None
                        };
                        let destination = chosen_destination(
                            &store,
                            &id.to_string(),
                            &safe_name(request.filename.as_deref()),
                            &directory,
                            request.confirm_destination == Some(true),
                        )?;
                        let status = if request.version == 6 {
                            store.prepare_native_capture(
                                &id.to_string(),
                                request.url.as_deref().context("invalid_message")?,
                                &destination,
                                request
                                    .total
                                    .as_deref()
                                    .map(str::parse)
                                    .transpose()
                                    .context("invalid_message")?,
                                request.context.as_ref().context("invalid_message")?,
                                early,
                            )?
                        } else {
                            store.prepare_capture_at(
                                &id.to_string(),
                                request.url.as_deref().context("invalid_message")?,
                                &destination,
                                request.etag.as_deref().context("invalid_message")?,
                                request
                                    .total
                                    .as_deref()
                                    .context("invalid_message")?
                                    .parse()
                                    .context("invalid_message")?,
                            )?
                        };
                        if request.confirm_destination == Some(true) {
                            store.remember_destination(&id.to_string(), &destination)?;
                        }
                        status
                    }
                    "status" => store.capture_status(&id.to_string())?,
                    "commit" => {
                        if request.browser_cancelled != Some(true) {
                            bail!("cancellation_not_confirmed");
                        }
                        store.commit_capture(&id.to_string())?
                    }
                    "abort" => store.abort_capture(&id.to_string())?,
                    _ => unreachable!(),
                };
                let activation = if request.kind == "commit" {
                    // Ownership is already committed. Launch failures are reported
                    // without releasing the job or resurrecting Chrome's transfer.
                    std::env::current_exe().ok().and_then(|executable| {
                        idmxl_engine::application::activate_capture(
                            &store,
                            &id.to_string(),
                            &executable,
                        )
                        .ok()
                    })
                } else {
                    None
                };
                return Ok(
                    serde_json::json!({"version":request.version,"accepted":true,"request_id":id.to_string(),"job_id":status.job_id,"filename":store.view(&status.job_id)?.name,"phase":status.phase,"expires":status.expires,"activation":activation}),
                );
            }
            if request.etag.is_some()
                || request.total.is_some()
                || request.browser_cancelled.is_some()
            {
                bail!("invalid_message");
            }
            let destination = chosen_destination(
                &store,
                &id.to_string(),
                &safe_name(request.filename.as_deref()),
                &directory,
                request.confirm_destination == Some(true),
            )?;
            let job = store.add_handoff(
                AddJob {
                    url: request.url.context("invalid_message")?,
                    destination: destination.clone(),
                    replayable: false,
                    expected_sha256: None,
                },
                &id.to_string(),
            )?;
            if request.confirm_destination == Some(true) {
                store.remember_destination(&id.to_string(), &destination)?;
            }
            // The transaction is committed before this acknowledgement. Nothing cancels browser downloads.
            Ok(
                serde_json::json!({"version":1,"accepted":true,"request_id":id.to_string(),"job_id":job.id}),
            )
        })();
        let reply = match result {
            Ok(value) => value,
            Err(error) => {
                let code = error.to_string();
                let known = [
                    "invalid_message",
                    "unsupported_message",
                    "invalid_request_id",
                    "handoff_id_conflict",
                    "invalid_url",
                    "unsupported_url_scheme",
                    "credentials_in_url_unsupported",
                    "capture_ineligible",
                    "capture_identity_mismatch",
                    "handoff_not_found",
                    "handoff_not_ready",
                    "handoff_aborted",
                    "handoff_already_committed",
                    "cancellation_not_confirmed",
                    "private_network_blocked",
                    "invalid_browser_message",
                    "browser_client_conflict",
                    "browser_capacity",
                    "user_cancelled",
                    "location_dialog_failed",
                    "destination_exists",
                    "destination_in_use",
                    "engine_busy",
                    "job_not_found",
                    "browser_cannot_resume",
                    "invalid_media_kind",
                    "invalid_media_manifest",
                    "live_media_unsupported",
                    "unsupported_media_protection_or_timeline",
                    "media_audio_selection_required",
                    "media_audio_group_mismatch",
                    "media_selection_changed",
                    "media_extension_mismatch",
                    "video_resolver_missing",
                    "video_resolver_untrusted",
                    "video_resolver_failed",
                    "video_resolver_timeout",
                    "video_page_unavailable",
                    "video_page_no_formats",
                    "video_page_https_required",
                ];
                serde_json::json!({"version":1,"accepted":false,"error":if known.contains(&code.as_str()){code.as_str()}else{"handoff_rejected"}})
            }
        };
        let mut encoded = serde_json::to_vec(&reply)?;
        if encoded.len() > MAX_FRAME {
            encoded = serde_json::to_vec(
                &serde_json::json!({"accepted":false,"error":"response_too_large"}),
            )?;
        }
        output.write_all(&(encoded.len() as u32).to_ne_bytes())?;
        output.write_all(&encoded)?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_is_bounded_and_rejects_truncation() {
        assert!(read_frame(&mut &[][..]).unwrap().is_none());
        assert!(read_frame(&mut &[1, 0][..]).is_err());
        assert!(read_frame(&mut &((MAX_FRAME + 1) as u32).to_ne_bytes()[..]).is_err());
        assert!(read_frame(&mut &[3, 0, 0, 0, b'{'][..]).is_err());
        assert_eq!(
            safe_name(Some("../../evil:stream.exe")),
            "_.._evil_stream.exe"
        );
    }
}
