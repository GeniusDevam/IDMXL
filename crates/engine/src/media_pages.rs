//! Resolve a single public video page; media bytes still go through IDMXL's engine.
use crate::{
    manifests::{Choice, Discovery, Piece, SourceHints, Track},
    media_proxy::PublicProxy,
    platform,
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use url::Url;

const YTDLP: &str = "f5389d3698ecde4ef06f4e6b1ce0294fe9ac1396228c8990b8d3416d6d177a7d";
const DENO: &str = "924397800533d3eb0ed0c889b20ad70e18b970d93acd8135bc043f425e528266";
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

pub(crate) fn youtube_page(url: &Url) -> Option<Url> {
    let id = match (url.host_str()?, url.path()) {
        ("youtu.be", path) => path.strip_prefix('/')?.to_owned(),
        ("youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com", "/watch") => {
            url.query_pairs()
                .find(|(key, _)| key == "v")?
                .1
                .into_owned()
        }
        (
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "www.youtube-nocookie.com",
            path,
        ) => path
            .strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/embed/"))?
            .to_owned(),
        _ => return None,
    };
    if url.port().is_some()
        || id.len() != 11
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return None;
    }
    Url::parse(&format!("https://www.youtube.com/watch?v={id}")).ok()
}

fn verified_binary(root: &Path, name: &str, limit: u64, expected: &str) -> Result<PathBuf> {
    let path = root.join(name);
    if !path.is_file() {
        bail!("video_resolver_missing");
    }
    let file = File::open(&path)?;
    let size = file.metadata()?.len();
    if platform::is_reparse(&path)?
        || size > limit
        || platform::hash_extent(&file, 0, size)? != expected
    {
        bail!("video_resolver_untrusted");
    }
    Ok(path)
}

fn resolve_page(url: &Url) -> Result<Vec<u8>> {
    let exe = std::env::current_exe()?;
    let root = exe
        .parent()
        .context("video_resolver_missing")?
        .join("video");
    if root.exists() && platform::is_reparse(&root)? {
        bail!("video_resolver_untrusted");
    }
    let resolver = verified_binary(&root, "yt-dlp.exe", 32 * 1024 * 1024, YTDLP)?;
    let deno = verified_binary(&root, "deno.exe", 128 * 1024 * 1024, DENO)?;
    let proxy = PublicProxy::start()?;
    let runtime = format!("deno:{}", deno.display());
    let mut command = Command::new(&resolver);
    command
        .current_dir(&root)
        .env_clear()
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-playlist",
            "--playlist-items",
            "1",
            "--no-remote-components",
            "--no-js-runtimes",
            "--js-runtimes",
            &runtime,
            "--proxy",
            &proxy.url,
            "--socket-timeout",
            "16",
            "--retries",
            "1",
            "--extractor-retries",
            "1",
            "--extractor-args",
            "youtube:skip=hls,dash",
            "--no-check-formats",
            "--dump-single-json",
            "--skip-download",
            "--batch-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().context("video_resolver_failed")?;
    #[cfg(windows)]
    let group = match crate::media_helper::ProcessGroup::new(&child, 5) {
        Ok(group) => group,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("video_resolver_failed");
        }
    };
    let stdout = child.stdout.take().context("video_resolver_failed")?;
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take((OUTPUT_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    });
    let started = Instant::now();
    let status = (|| {
        writeln!(
            child.stdin.take().context("video_resolver_failed")?,
            "{url}"
        )?;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if started.elapsed() >= Duration::from_secs(95) {
                bail!("video_resolver_timeout");
            }
            thread::sleep(Duration::from_millis(40));
        }
    })();
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // Close the job first so no surviving child can hold an output pipe open.
    #[cfg(windows)]
    drop(group);
    let data = output
        .join()
        .map_err(|_| anyhow::anyhow!("video_resolver_failed"))?
        .context("video_resolver_failed")?;
    if !status?.success() || data.len() > OUTPUT_LIMIT {
        bail!("video_page_unavailable");
    }
    Ok(data)
}

#[derive(Deserialize)]
struct Page {
    id: String,
    #[serde(default, rename = "_type")]
    kind: Option<String>,
    #[serde(default)]
    live_status: Option<String>,
    #[serde(default)]
    is_live: bool,
    #[serde(default)]
    formats: Vec<Value>,
}

#[derive(Deserialize)]
struct Format {
    format_id: String,
    url: Option<String>,
    protocol: Option<String>,
    ext: Option<String>,
    vcodec: Option<String>,
    acodec: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    abr: Option<f64>,
    language: Option<String>,
    format_note: Option<String>,
    has_drm: Option<bool>,
    fragments: Option<serde::de::IgnoredAny>,
    language_preference: Option<f64>,
    #[serde(default)]
    http_headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    downloader_options: DownloaderOptions,
    /// Unix seconds from which the site accepts this address.
    #[serde(default)]
    available_at: Option<f64>,
}
#[derive(Default, Deserialize)]
struct DownloaderOptions {
    http_chunk_size: Option<u64>,
}

impl Format {
    /// The resolver knows what its site expects: some slow down a response that
    /// asks for more than a few megabytes, or that names a different client.
    fn hints(&self) -> SourceHints {
        SourceHints {
            headers: self
                .http_headers
                .iter()
                .filter(|(name, value)| {
                    [
                        "user-agent",
                        "accept",
                        "accept-language",
                        "referer",
                        "origin",
                    ]
                    .contains(&name.to_ascii_lowercase().as_str())
                        && value.len() <= 1024
                        && !value.contains(['\r', '\n', '\0'])
                })
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            max_request_bytes: self
                .downloader_options
                .http_chunk_size
                .map(|n| n.clamp(1024 * 1024, 128 * 1024 * 1024)),
            not_before: self
                .available_at
                .filter(|at| at.is_finite() && *at > 0.)
                .map(|at| (at * 1000.).ceil() as i64),
        }
    }
    fn choice(&self, page_url: &Url, page_id: &str) -> Option<Choice> {
        if self.protocol.as_deref() != Some("https")
            || self.has_drm == Some(true)
            || self.fragments.is_some()
            || self.format_id.len() > 100
        {
            return None;
        }
        let source = platform::checked_url(self.url.as_deref()?).ok()?;
        if source.scheme() != "https" || source.port().is_some() || source.fragment().is_some() {
            return None;
        }
        let media_type = self.ext.as_deref()?;
        if !["mp4", "m4a", "webm", "mp3", "mov", "ogg", "wav", "mkv"].contains(&media_type) {
            return None;
        }
        let video = self
            .vcodec
            .as_deref()
            .filter(|codec| !matches!(*codec, "" | "none" | "images" | "unknown"));
        let audio = self
            .acodec
            .as_deref()
            .filter(|codec| !matches!(*codec, "" | "none" | "unknown"));
        let role = match (video, audio) {
            (Some(_), Some(_)) => "muxed",
            (Some(_), None) => "video",
            (None, Some(_)) => "audio",
            (None, None) if matches!(media_type, "mp4" | "webm" | "mov" | "mkv") => "muxed",
            (None, None) => return None,
        };
        let label = match role {
            "audio" => format!(
                "{} · {} kbps · {}",
                self.language.as_deref().unwrap_or("Audio"),
                self.abr.unwrap_or_default().round(),
                audio.unwrap_or_default()
            ),
            _ if self.height.is_some_and(|height| height > 0) => format!(
                "{}p{} · {} · {}",
                self.height.unwrap_or_default(),
                self.fps
                    .filter(|fps| *fps > 30.0)
                    .map(|fps| format!("{fps:.0}"))
                    .unwrap_or_default(),
                media_type.to_uppercase(),
                video.unwrap_or_default()
            ),
            _ => format!("Original · {}", media_type.to_uppercase()),
        };
        let note = self.format_note.as_deref().unwrap_or_default();
        let label = if role == "audio" && !note.is_empty() {
            format!("{label} · {note}")
        } else {
            label
        };
        // Signed CDN URLs expire and vary between inspections. Tie the selection
        // to the page, media identity and stable format metadata instead.
        let key = serde_json::json!([
            page_url.as_str(),
            page_id,
            self.format_id,
            media_type,
            video,
            audio,
            self.language,
            self.width,
            self.height,
            self.fps
        ]);
        let id = format!("{:x}", Sha256::digest(key.to_string()));
        Some(Choice {
            id,
            label,
            role: role.into(),
            url: source.to_string(),
            width: self.width,
            height: self.height,
            group: None,
            track: Some(Track {
                hints: Some(self.hints()),
                role: role.into(),
                pieces: vec![Piece {
                    url: source.into(),
                    range: None,
                }],
                width: self.width,
                height: self.height,
                duration: None,
            }),
        })
    }
}

fn flattened(format: &Format) -> bool {
    format
        .format_note
        .as_deref()
        .is_some_and(|note| note.split([',', ' ']).any(|word| word == "DRC"))
}

fn formats(url: &Url, output: &[u8]) -> Result<Discovery> {
    let page: Page = serde_json::from_slice(output).context("video_page_unavailable")?;
    if page.is_live
        || matches!(
            page.live_status.as_deref(),
            Some("is_live" | "is_upcoming" | "post_live")
        )
    {
        bail!("live_media_unsupported");
    }
    if !matches!(page.kind.as_deref(), None | Some("video"))
        || page.id.is_empty()
        || page.id.len() > 256
    {
        bail!("video_page_unavailable");
    }
    let mut available: Vec<_> = page
        .formats
        .into_iter()
        .filter_map(|value| serde_json::from_value::<Format>(value).ok())
        .filter_map(|format| format.choice(url, &page.id).map(|choice| (format, choice)))
        .collect();
    available.sort_by(|(a, first), (b, second)| {
        (first.role == "audio")
            .cmp(&(second.role == "audio"))
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| {
                b.fps
                    .unwrap_or_default()
                    .total_cmp(&a.fps.unwrap_or_default())
            })
            .then_with(|| {
                b.language_preference
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&a.language_preference.unwrap_or(f64::NEG_INFINITY))
            })
            // "DRC" tracks have their dynamic range flattened. Offer the original first.
            .then_with(|| flattened(a).cmp(&flattened(b)))
            .then_with(|| {
                b.abr
                    .unwrap_or_default()
                    .total_cmp(&a.abr.unwrap_or_default())
            })
    });
    let mut ids = HashSet::new();
    let mut videos = Vec::new();
    let mut audio = Vec::new();
    for (_, choice) in available {
        if ids.insert(choice.id.clone()) {
            let list = if choice.role == "audio" {
                &mut audio
            } else {
                &mut videos
            };
            if list.len() < 100 {
                list.push(choice);
            }
        }
    }
    videos.extend(audio);
    if videos.is_empty() {
        bail!("video_page_no_formats");
    }
    Ok(Discovery {
        kind: "page".into(),
        choices: videos,
    })
}

pub(crate) fn discover(url: Url) -> Result<Discovery> {
    if url.scheme() != "https" || url.port().is_some() {
        bail!("video_page_https_required");
    }
    let mut url = youtube_page(&url).unwrap_or(url);
    url.set_fragment(None);
    formats(&url, &resolve_page(&url)?)
}

impl crate::Store {
    pub(crate) fn resolve_media(
        &self,
        value: &str,
        public_only: bool,
        kind: Option<&str>,
        refresh: bool,
    ) -> Result<Discovery> {
        let source = platform::checked_url(value)?;
        let youtube = youtube_page(&source);
        if kind != Some("page") && !(kind.is_none() && youtube.is_some()) {
            return crate::manifests::discover_as(value, public_only, kind);
        }

        let mut source = youtube.unwrap_or(source);
        source.set_fragment(None);
        let key = format!("{:x}", Sha256::digest(source.as_str()));
        let now = crate::store::now();
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS media_lookup(
                key TEXT PRIMARY KEY, expires INTEGER NOT NULL, tracks BLOB NOT NULL
             )",
        )?;
        if !refresh {
            let cached: Option<Vec<u8>> = self
                .db
                .query_row(
                    "SELECT tracks FROM media_lookup WHERE key=?1 AND expires>?2",
                    params![key, now],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(cached) = cached
                && let Ok(data) = platform::unprotect(&cached)
                && let Ok(discovery) = serde_json::from_slice(&data)
            {
                return Ok(discovery);
            }
        }
        let discovery = discover(source)?;
        let expires = crate::store::now() + 5 * 60 * 1000;
        let data = platform::protect(&serde_json::to_vec(&discovery)?)?;
        let tx = self.write_transaction()?;
        tx.execute("DELETE FROM media_lookup WHERE expires<=?1", [now])?;
        tx.execute(
            "INSERT INTO media_lookup VALUES(?1,?2,?3)
             ON CONFLICT(key) DO UPDATE SET expires=excluded.expires,tracks=excluded.tracks",
            params![key, expires, data],
        )?;
        tx.execute(
            "DELETE FROM media_lookup WHERE key IN (
                SELECT key FROM media_lookup ORDER BY expires DESC,key LIMIT -1 OFFSET 12
             )",
            [],
        )?;
        tx.commit()?;
        Ok(discovery)
    }

    pub fn inspect_media(
        &self,
        url: &str,
        public_only: bool,
        kind: Option<&str>,
    ) -> Result<crate::manifests::Inspection> {
        Ok(self.resolve_media(url, public_only, kind, true)?.view())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_lookup_keeps_stable_track_ids_and_filters_unsupported_formats() {
        let url = Url::parse("https://www.youtube.com/watch?v=zVmnw-sgJPA").unwrap();
        let page = |token: &str| {
            serde_json::json!({
                "id": "zVmnw-sgJPA",
                "formats": [
                    {"format_id":"bad", "protocol":"https", "ext":"mp4", "has_drm":true},
                    {"format_id":"internal", "protocol":"https", "ext":"mp4", "vcodec":"avc1", "url":"file:///secrets"},
                    {"format_id":"v", "protocol":"https", "ext":"mp4", "vcodec":"av01", "acodec":"none",
                        "url":format!("https://example.org/video?token={token}"), "width":3840,"height":2160,"fps":60},
                    {"format_id":"a", "protocol":"https", "ext":"m4a", "vcodec":"none","acodec":"aac",
                        "http_headers":{"User-Agent":"fixture","Cookie":"private=1","Accept":"bad\r\nX: y"},
                        "downloader_options":{"http_chunk_size":10485760,"other":true}, "available_at":1700000000.25,
                        "format_note":"medium", "abr":128.0,
                        "url":"https://example.org/audio", "language":"en", "language_preference":10.0},
                    {"format_id":"a-drc", "protocol":"https", "ext":"m4a", "vcodec":"none","acodec":"aac",
                        "format_note":"medium, DRC", "abr":129.0,
                        "url":"https://example.org/flat", "language":"en", "language_preference":10.0},
                ]
            })
        };
        let a = formats(&url, &serde_json::to_vec(&page("old")).unwrap()).unwrap();
        let b = formats(&url, &serde_json::to_vec(&page("new")).unwrap()).unwrap();
        assert_eq!(a.choices.len(), 3);
        assert_eq!(a.choices[0].role, "video");
        assert_eq!(a.choices[1].role, "audio");
        assert_eq!(a.choices[0].id, b.choices[0].id);
        assert_ne!(a.choices[0].url, b.choices[0].url);
        assert!(!serde_json::to_string(&a.view()).unwrap().contains("token="));
        let hints = |i: usize| a.choices[i].track.clone().unwrap().hints.unwrap();
        assert!(
            a.choices[2].label.contains("DRC"),
            "the original audio comes first"
        );
        assert_eq!(hints(0).max_request_bytes, None);
        assert_eq!(hints(0).not_before, None);
        assert_eq!(hints(1).not_before, Some(1_700_000_000_250));
        assert_eq!(hints(1).max_request_bytes, Some(10 << 20));
        // Resolver output never adds credentials or extra header lines.
        assert_eq!(
            hints(1).headers,
            [("User-Agent".to_string(), "fixture".to_string())]
        );
    }
}
