use std::{
    collections::HashMap,
    fs::File,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use curl::{
    easy::{Easy2, Handler, List, WriteError},
    multi::Multi,
};

use crate::{hash::Sha256, model::Extent, platform};

pub(crate) const RECOVERY_BLOCK: u64 = 1024 * 1024;
const WRITE_BATCH: usize = 128 * 1024;
/// Fewer, larger callbacks than libcurl's 16 KiB default. One buffer per multi.
const RECEIVE_BUFFER: usize = 256 * 1024;
/// A strong ETag always starts with a quote, so this prefix cannot collide.
pub(crate) const DATE_VALIDATOR: &str = "lm:";

/// Server-side trouble that commonly clears without any change to the file.
pub(crate) fn transient_status(status: u32) -> bool {
    matches!(status, 408 | 425 | 500 | 502 | 504 | 520..=524)
}

/// Connection problems between this computer and the server. They say nothing
/// about the file, so they never consume its durable retry budget.
pub(crate) fn connectivity_error(error: &curl::Error) -> bool {
    matches!(error.code(), 5 | 6 | 7 | 28 | 55 | 56)
}

#[derive(Debug, Default, Clone)]
pub struct Headers {
    pub status: u32,
    pub protocol: String,
    pub fields: HashMap<String, String>,
}

impl Headers {
    pub fn length(&self) -> Option<u64> {
        self.fields.get("content-length")?.parse().ok()
    }
    pub fn etag(&self) -> Option<String> {
        let tag = self.fields.get("etag")?;
        (tag.starts_with('"')
            && tag.ends_with('"')
            && tag.len() >= 2
            && !tag[1..tag.len() - 1].contains('"'))
        .then(|| tag.clone())
    }
    /// Identity for conditional ranges: a strong ETag, or Last-Modified when RFC
    /// 9110 section 8.8.2.2 lets a client treat it as strong. The origin's own
    /// Date must be clearly later than the modification; that rejects generated
    /// pages stamped "now". A minute is stricter than the required second.
    pub fn validator(&self) -> Option<String> {
        self.etag().or_else(|| {
            let raw = self.fields.get("last-modified")?;
            let modified = httpdate::parse_http_date(raw).ok()?;
            let served = httpdate::parse_http_date(self.fields.get("date")?).ok()?;
            (served.duration_since(modified).ok()? >= Duration::from_secs(60))
                .then(|| format!("{DATE_VALIDATOR}{raw}"))
        })
    }
    fn matches_validator(&self, expected: &str) -> bool {
        match expected.strip_prefix(DATE_VALIDATOR) {
            Some(date) => self.fields.get("last-modified").is_some_and(|v| v == date),
            None => self.etag().as_deref() == Some(expected),
        }
    }
    pub fn identity_encoding(&self) -> bool {
        self.fields
            .get("content-encoding")
            .is_none_or(|s| s.eq_ignore_ascii_case("identity"))
    }
}

#[derive(Debug, Clone)]
pub enum Mode {
    Probe,
    Sequential,
    Range {
        offset: u64,
        length: u64,
        total: u64,
        validator: String,
    },
}

pub struct Receiver {
    pub mode: Mode,
    pub headers: Headers,
    pub bytes: u64,
    pub error: Option<&'static str>,
    pub(crate) hash: Sha256,
    pub(crate) completed: Vec<Extent>,
    pub(crate) block_bytes: u64,
    pub(crate) instrument: bool,
    pub(crate) write_ms: f64,
    pub(crate) hash_ms: f64,
    pub(crate) storage: Option<crate::storage::Target>,
    pub(crate) disk_paused: bool,
    pub(crate) backpressure_events: u64,
    /// Bytes still wanted from this response after another connection took over
    /// its tail. Always a whole number of recovery blocks.
    pub(crate) cap: Option<u64>,
    /// Keep a small body here instead of writing it to a file.
    pub(crate) memory: Option<Vec<u8>>,
    expected_content_type: Option<String>,
    buffer: Vec<u8>,
    file: Option<Arc<File>>,
    stop: Arc<AtomicBool>,
    ready: bool,
    header_bytes: usize,
}

impl Receiver {
    pub fn new(mode: Mode, file: Option<Arc<File>>, stop: Arc<AtomicBool>) -> Self {
        Self {
            mode,
            headers: Headers::default(),
            bytes: 0,
            error: None,
            hash: Sha256::new(),
            completed: Vec::new(),
            block_bytes: 0,
            instrument: false,
            write_ms: 0.,
            hash_ms: 0.,
            storage: None,
            disk_paused: false,
            backpressure_events: 0,
            cap: None,
            memory: None,
            expected_content_type: None,
            buffer: Vec::new(),
            file,
            stop,
            ready: false,
            header_bytes: 0,
        }
    }
    pub fn digest(&mut self) -> String {
        self.hash.finish()
    }

    fn write_buffer(&mut self, offset: u64) -> bool {
        if let Some(file) = &self.file {
            let start = self.instrument.then(std::time::Instant::now);
            let result = platform::write_at(file, &self.buffer, offset);
            if let Some(start) = start {
                self.write_ms += crate::performance::milliseconds(start);
            }
            if result.is_err() {
                self.error = Some("storage_write_failed");
                return false;
            }
            crate::fault::point("after_body_write");
        }
        self.buffer.clear();
        true
    }
    fn validate(&self) -> Result<(), &'static str> {
        let status = self.headers.status;
        if (300..400).contains(&status) {
            return Ok(());
        }
        if status == 412 {
            return Err("resource_changed");
        }
        if matches!(status, 429 | 503) {
            return Err("server_throttled");
        }
        if transient_status(status) {
            return Err("server_unavailable");
        }
        if !(200..300).contains(&status) {
            return Err("http_request_failed");
        }
        if !self.headers.identity_encoding() {
            return Err("encoded_response_unsupported");
        }
        if self.expected_content_type.as_ref().is_some_and(|expected| {
            let actual = self
                .headers
                .fields
                .get("content-type")
                .map(|s| s.split(';').next().unwrap_or("").trim());
            actual.is_some_and(|actual| !actual.eq_ignore_ascii_case(expected))
        }) {
            return Err("capture_content_changed");
        }
        match &self.mode {
            Mode::Probe => {
                if status == 206 {
                    let range = self
                        .headers
                        .fields
                        .get("content-range")
                        .and_then(|s| parse_range(s))
                        .ok_or("invalid_content_range")?;
                    if range.0 != 0 || range.1 != 0 || range.2 == 0 {
                        return Err("invalid_content_range");
                    }
                } else if status != 200 {
                    return Err("unexpected_response");
                }
            }
            Mode::Sequential => {
                if status != 200 {
                    return Err("unexpected_partial_response");
                }
            }
            Mode::Range {
                offset,
                length,
                total,
                validator,
            } => {
                if status != 206 {
                    return Err("range_ignored");
                }
                let expected_end = offset
                    .checked_add(*length)
                    .and_then(|n| n.checked_sub(1))
                    .ok_or("invalid_content_range")?;
                if self
                    .headers
                    .fields
                    .get("content-range")
                    .and_then(|s| parse_range(s))
                    != Some((*offset, expected_end, *total))
                {
                    return Err("invalid_content_range");
                }
                if !self.headers.matches_validator(validator) {
                    return Err("resource_changed");
                }
                if self.headers.length().is_some_and(|n| n != *length) {
                    return Err("invalid_content_length");
                }
            }
        }
        Ok(())
    }
}

impl Handler for Receiver {
    fn header(&mut self, line: &[u8]) -> bool {
        self.header_bytes += line.len();
        if self.header_bytes > 65536 {
            self.error = Some("headers_too_large");
            return false;
        }
        let Ok(value) = std::str::from_utf8(line) else {
            self.error = Some("invalid_header");
            return false;
        };
        let value = value.trim_end_matches(['\r', '\n']);
        if value.starts_with("HTTP/") {
            self.headers = Headers::default();
            self.headers.protocol = match value.split_whitespace().next().unwrap_or_default() {
                "HTTP/1.0" => "HTTP/1.0",
                "HTTP/1.1" => "HTTP/1.1",
                "HTTP/2" => "HTTP/2",
                "HTTP/3" => "HTTP/3",
                _ => "unknown",
            }
            .to_owned();
            self.ready = false;
            self.headers.status = value
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if value.is_empty() {
            if self.headers.status < 200 {
                return true;
            }
            if let Err(error) = self.validate() {
                self.error = Some(error);
                return false;
            }
            self.ready = true;
        } else if let Some((name, value)) = value.split_once(':') {
            let name = name.to_ascii_lowercase();
            let value = value.trim().to_owned();
            if matches!(
                name.as_str(),
                "content-length" | "content-range" | "etag" | "content-encoding"
            ) && self.headers.fields.contains_key(&name)
            {
                self.error = Some("duplicate_identity_header");
                return false;
            }
            if name == "content-length" && value.parse::<u64>().is_err() {
                self.error = Some("invalid_content_length");
                return false;
            }
            self.headers.fields.insert(name, value);
        }
        true
    }

    fn write(&mut self, data: &[u8]) -> Result<usize, WriteError> {
        if self.stop.load(Ordering::Relaxed) {
            self.error = Some("transfer_interrupted");
            return Ok(0);
        }
        if !self.ready {
            self.error = Some("unvalidated_body");
            return Ok(0);
        }
        if (300..400).contains(&self.headers.status) {
            // Redirect bodies are unnecessary. The caller validates Location explicitly.
            return Ok(0);
        }
        let (offset, limit) = match self.mode {
            Mode::Probe => {
                if self.headers.status == 200 {
                    return Ok(0);
                }
                (0, Some(1))
            }
            Mode::Sequential => (0, self.headers.length()),
            Mode::Range { offset, length, .. } => (offset, Some(length)),
        };
        // The tail beyond the cap belongs to another request. Keep the wanted
        // prefix and end this response; the scheduler treats it as complete.
        let data = match self.cap {
            Some(cap) if self.bytes >= cap => return Ok(0),
            Some(cap) => &data[..data.len().min((cap - self.bytes) as usize)],
            None => data,
        };
        let Some(end) = self.bytes.checked_add(data.len() as u64) else {
            self.error = Some("body_too_large");
            return Ok(0);
        };
        if limit.is_some_and(|n| end > n) {
            self.error = Some("body_exceeds_lease");
            return Ok(0);
        }
        if let Mode::Range { offset, length, .. } = self.mode {
            if let Some(storage) = &self.storage {
                let phase = self.instrument.then(std::time::Instant::now);
                let result = storage.sender.write(
                    storage.token,
                    storage.start,
                    storage.length,
                    offset + self.bytes,
                    data,
                );
                if let Some(phase) = phase {
                    self.write_ms += crate::performance::milliseconds(phase);
                }
                match result {
                    Ok(true) => {
                        self.bytes = end;
                        self.block_bytes = if end == length {
                            end
                        } else {
                            end / RECOVERY_BLOCK * RECOVERY_BLOCK
                        };
                        return Ok(data.len());
                    }
                    Ok(false) => {
                        self.disk_paused = true;
                        self.backpressure_events += 1;
                        return Err(WriteError::Pause);
                    }
                    Err(_) => {
                        self.error = Some("storage_write_failed");
                        return Ok(0);
                    }
                }
            }
            let accepted_before = self.bytes;
            let blocks_before = self.block_bytes;
            let completed_before = self.completed.len();
            let mut remaining = data;
            while !remaining.is_empty() {
                let count = remaining
                    .len()
                    .min(WRITE_BATCH - self.buffer.len())
                    .min((RECOVERY_BLOCK - self.bytes % RECOVERY_BLOCK) as usize);
                self.buffer.extend_from_slice(&remaining[..count]);
                let start = self.instrument.then(std::time::Instant::now);
                self.hash.update(&remaining[..count]);
                if let Some(start) = start {
                    self.hash_ms += crate::performance::milliseconds(start);
                }
                self.bytes += count as u64;
                remaining = &remaining[count..];
                let boundary = self.bytes.is_multiple_of(RECOVERY_BLOCK) || self.bytes == length;
                if (self.buffer.len() == WRITE_BATCH || boundary)
                    && !self.write_buffer(offset + self.bytes - self.buffer.len() as u64)
                {
                    self.bytes = accepted_before;
                    self.block_bytes = blocks_before;
                    self.completed.truncate(completed_before);
                    return Ok(0);
                }
                if boundary {
                    let size = if self.bytes.is_multiple_of(RECOVERY_BLOCK) {
                        RECOVERY_BLOCK
                    } else {
                        self.bytes % RECOVERY_BLOCK
                    };
                    self.completed.push(Extent {
                        offset: offset + self.bytes - size,
                        length: size,
                        digest: self.hash.finish(),
                    });
                    self.block_bytes += size;
                }
            }
            return Ok(data.len());
        }
        if let Some(memory) = &mut self.memory {
            if end > crate::media_segments::SEGMENT_LIMIT {
                self.error = Some("segment_too_large");
                return Ok(0);
            }
            memory.extend_from_slice(data);
            self.bytes = end;
            return Ok(data.len());
        }
        if let Some(file) = &self.file {
            let start = self.instrument.then(std::time::Instant::now);
            if platform::write_at(file, data, offset + self.bytes).is_err() {
                self.error = Some("storage_write_failed");
                return Ok(0);
            }
            if let Some(start) = start {
                self.write_ms += crate::performance::milliseconds(start);
            }
            crate::fault::point("after_body_write");
        }
        let start = self.instrument.then(std::time::Instant::now);
        self.hash.update(data);
        if let Some(start) = start {
            self.hash_ms += crate::performance::milliseconds(start);
        }
        self.bytes = end;
        Ok(data.len())
    }

    fn progress(
        &mut self,
        _total: f64,
        _received: f64,
        _upload_total: f64,
        _uploaded: f64,
    ) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            self.error = Some("transfer_interrupted");
            false
        } else {
            true
        }
    }
}

pub fn handle(
    url: &str,
    mode: Mode,
    file: Option<Arc<File>>,
    stop: Arc<AtomicBool>,
    speed: u64,
    public_only: bool,
) -> Result<Easy2<Receiver>> {
    handle_context(url, mode, file, stop, speed, public_only, None)
}

pub fn handle_context(
    url: &str,
    mode: Mode,
    file: Option<Arc<File>>,
    stop: Arc<AtomicBool>,
    speed: u64,
    public_only: bool,
    context: Option<&crate::request_context::RequestContext>,
) -> Result<Easy2<Receiver>> {
    platform::checked_url(url)?;
    let mut headers = List::new();
    headers.append("Accept-Encoding: identity")?;
    if let Mode::Range { validator, .. } = &mode {
        headers.append(&match validator.strip_prefix(DATE_VALIDATOR) {
            Some(date) => format!("If-Unmodified-Since: {date}"),
            None => format!("If-Match: {validator}"),
        })?;
    }
    if let Some(context) = context {
        context.append(url, &mut headers)?;
    }
    let range = match &mode {
        Mode::Probe => Some("0-0".to_owned()),
        Mode::Range { offset, length, .. } => Some(format!("{offset}-{}", offset + length - 1)),
        Mode::Sequential => None,
    };
    let mut easy = Easy2::new(Receiver::new(mode, file, stop));
    if let Some(context) = context {
        easy.get_mut().expected_content_type = context.content_type.clone();
    }
    easy.url(url)?;
    if public_only {
        crate::network::pin_public(&mut easy, url)?;
    }
    easy.follow_location(false)?;
    easy.proxy("")?;
    easy.useragent(concat!("IDMXL/", env!("CARGO_PKG_VERSION")))?;
    easy.http_headers(headers)?;
    easy.http_content_decoding(false)?;
    easy.buffer_size(RECEIVE_BUFFER)?;
    easy.tcp_keepalive(true)?;
    easy.progress(true)?;
    easy.connect_timeout(Duration::from_secs(15))?;
    easy.low_speed_limit(1)?;
    easy.low_speed_time(Duration::from_secs(30))?;
    easy.ssl_verify_peer(true)?;
    easy.ssl_verify_host(true)?;
    #[cfg(feature = "fault-injection")]
    if let Some(ca) = std::env::var_os("IDMXL_TEST_CA") {
        easy.cainfo(std::path::PathBuf::from(ca))?;
    }
    if let Some(range) = range {
        easy.range(&range)?;
    }
    if speed > 0 {
        easy.max_recv_speed(speed)?;
    }
    Ok(easy)
}

#[derive(Debug)]
pub struct Probe {
    pub resolved: String,
    pub total: Option<u64>,
    /// Strong ETag, or a date validator with the `lm:` prefix.
    pub etag: Option<String>,
    pub ranged: bool,
}

#[derive(Debug, Clone)]
pub struct Throttled {
    pub url: String,
    pub delay: Option<Duration>,
    /// Zero when the server could not be reached at all.
    pub status: u32,
    pub invalid_retry_after: bool,
    /// The origin's shared cooldown and request pacing already include this event.
    pub paced: bool,
}
impl Throttled {
    pub(crate) fn unreachable(url: &str) -> Self {
        Self {
            url: url.into(),
            delay: None,
            status: 0,
            invalid_retry_after: false,
            paced: false,
        }
    }
    /// Only an explicit rate limit should slow later requests to this origin.
    pub(crate) fn rate_limited(&self) -> bool {
        matches!(self.status, 429 | 503)
    }
    pub(crate) fn response(url: &str, headers: &Headers) -> Self {
        let raw = headers.fields.get("retry-after");
        let delay = raw.and_then(|s| crate::engine::server_delay(s));
        Self {
            url: url.into(),
            delay,
            status: headers.status,
            invalid_retry_after: raw.is_some() && delay.is_none(),
            paced: false,
        }
    }
    /// The code to record when this event cannot be waited out.
    pub(crate) fn code(&self) -> &'static str {
        match self.status {
            0 => "transfer_transport_failed",
            429 | 503 => "server_throttled",
            _ => "server_unavailable",
        }
    }
}
impl std::fmt::Display for Throttled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}
impl std::error::Error for Throttled {}

pub fn probe(url: &str, stop: Arc<AtomicBool>, public_only: bool) -> Result<Probe> {
    probe_context(url, stop, public_only, true, None)
}
pub fn probe_exact(url: &str, stop: Arc<AtomicBool>, public_only: bool) -> Result<Probe> {
    probe_context(url, stop, public_only, false, None)
}
pub fn probe_context(
    url: &str,
    stop: Arc<AtomicBool>,
    public_only: bool,
    redirects: bool,
    context: Option<&crate::request_context::RequestContext>,
) -> Result<Probe> {
    probe_with(&client()?, url, stop, public_only, redirects, context)
}

/// A connection pool for one kind of traffic. Each transfer gets its own
/// connection, so parallel ranges are not folded into one HTTP/2 socket with a
/// single congestion window and per-connection server limit.
pub(crate) fn client() -> Result<Multi> {
    let mut multi = Multi::new();
    multi.pipelining(false, false)?;
    multi.set_max_connects(32)?;
    Ok(multi)
}

/// Run one request to completion on a shared pool, leaving a reusable connection.
fn perform_on(
    multi: &Multi,
    easy: Easy2<Receiver>,
) -> Result<(Easy2<Receiver>, Result<(), curl::Error>)> {
    let handle = multi.add2(easy)?;
    let mut result = Ok(());
    while multi.perform()? != 0 {
        multi.wait(&mut [], Duration::from_millis(50))?;
    }
    multi.messages(|message| {
        if let Some(value) = message.result_for2(&handle) {
            result = value;
        }
    });
    Ok((multi.remove2(handle)?, result))
}

/// Probe on the pool that will carry the body, so its connection is reused.
pub(crate) fn probe_with(
    multi: &Multi,
    url: &str,
    stop: Arc<AtomicBool>,
    public_only: bool,
    redirects: bool,
    context: Option<&crate::request_context::RequestContext>,
) -> Result<Probe> {
    let mut resolved = url.to_owned();
    let mut redirected = 0;
    let mut ignored = 0;
    loop {
        if redirected > 5 {
            bail!("too_many_redirects");
        }
        let mut easy = handle_context(
            &resolved,
            Mode::Probe,
            None,
            stop.clone(),
            0,
            public_only,
            context,
        )?;
        easy.timeout(Duration::from_secs(20))?;
        let (easy, result) = perform_on(multi, easy)?;
        let receiver = easy.get_ref();
        if stop.load(Ordering::Relaxed) {
            bail!("transfer_interrupted");
        }
        if let Some(error) = receiver.error {
            if matches!(error, "server_throttled" | "server_unavailable") {
                return Err(anyhow::Error::new(Throttled::response(
                    &resolved,
                    &receiver.headers,
                )));
            }
            bail!("{error}");
        }
        let status = receiver.headers.status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if !redirects {
                bail!("capture_ineligible");
            }
            let location = receiver
                .headers
                .fields
                .get("location")
                .ok_or_else(|| anyhow::anyhow!("redirect_without_location"))?;
            let next = platform::checked_url(&resolved)?
                .join(location)
                .map_err(|_| anyhow::anyhow!("invalid_redirect"))?;
            platform::checked_url(next.as_str())?;
            if platform::checked_url(&resolved)?.scheme() == "https" && next.scheme() != "https" {
                bail!("insecure_redirect");
            }
            resolved = next.to_string();
            redirected += 1;
            continue;
        }
        // A cache that does not hold a large file yet can answer the first range
        // with the whole file and later ones correctly. Believing that answer would
        // commit gigabytes to one response that cannot be resumed.
        if status == 200 && ignored < 2 && worth_asking_again(&receiver.headers) {
            ignored += 1;
            std::thread::sleep(Duration::from_millis(250) * ignored);
            continue;
        }
        if status == 200 {
            // The deliberate early body abort bounds a server that ignored the range probe.
            if receiver
                .headers
                .length()
                .is_some_and(|n| n > i64::MAX as u64)
            {
                bail!("file_too_large");
            }
            return Ok(Probe {
                resolved,
                total: receiver.headers.length(),
                etag: None,
                ranged: false,
            });
        }
        if let Err(error) = result {
            if connectivity_error(&error) || matches!(error.code(), 18 | 52) {
                return Err(Throttled::unreachable(&resolved).into());
            }
            bail!("{}", transport_error(&error));
        }
        if status != 206 || receiver.bytes != 1 {
            bail!("invalid_probe_response");
        }
        let total = receiver
            .headers
            .fields
            .get("content-range")
            .and_then(|s| parse_range(s))
            .map(|r| r.2);
        if total.is_some_and(|n| n > i64::MAX as u64) {
            bail!("file_too_large");
        }
        let etag = receiver.headers.validator();
        return Ok(Probe {
            resolved,
            total,
            ranged: etag.is_some(),
            etag,
        });
    }
}

fn worth_asking_again(headers: &Headers) -> bool {
    headers.length().is_some_and(|n| n >= 8 * RECOVERY_BLOCK)
        && headers.validator().is_some()
        && headers
            .fields
            .get("accept-ranges")
            .is_none_or(|value| !value.eq_ignore_ascii_case("none"))
}

pub fn transport_error(error: &curl::Error) -> &'static str {
    if matches!(error.code(), 35 | 51 | 58 | 60 | 77) {
        "tls_verification_failed"
    } else {
        "transfer_transport_failed"
    }
}

pub fn parse_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix("bytes ")?;
    let (extent, total) = value.split_once('/')?;
    let (start, end) = extent.split_once('-')?;
    let (start, end, total) = (
        start.parse::<u64>().ok()?,
        end.parse::<u64>().ok()?,
        total.parse::<u64>().ok()?,
    );
    (start <= end && end < total).then_some((start, end, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn buffered_range_storage_failure_never_emits_a_recovery_extent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("readonly.bin");
        std::fs::write(&path, b"original").unwrap();
        let mut receiver = Receiver::new(
            Mode::Range {
                offset: 0,
                length: 3,
                total: 3,
                validator: "\"a\"".into(),
            },
            Some(Arc::new(File::open(&path).unwrap())),
            Arc::new(AtomicBool::new(false)),
        );
        for line in [
            b"HTTP/1.1 206 Partial Content\r\n".as_slice(),
            b"Content-Range: bytes 0-2/3\r\n",
            b"Content-Length: 3\r\n",
            b"ETag: \"a\"\r\n",
            b"\r\n",
        ] {
            assert!(receiver.header(line));
        }
        assert_eq!(receiver.write(b"new").unwrap(), 0);
        assert_eq!(receiver.bytes, 0);
        assert_eq!(receiver.block_bytes, 0);
        assert!(receiver.completed.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }
    #[test]
    fn failed_storage_write_does_not_claim_received_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("readonly.bin");
        std::fs::write(&path, b"original").unwrap();
        let file = Arc::new(File::open(&path).unwrap());
        let mut receiver = Receiver::new(
            Mode::Sequential,
            Some(file),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(receiver.header(b"HTTP/1.1 200 OK\r\n"));
        assert!(receiver.header(b"Content-Length: 3\r\n"));
        assert!(receiver.header(b"\r\n"));
        assert_eq!(receiver.write(b"new").unwrap(), 0);
        assert_eq!(receiver.bytes, 0);
        assert_eq!(receiver.error, Some("storage_write_failed"));
        assert_eq!(std::fs::read(path).unwrap(), b"original");
    }
    fn headers(fields: &[(&str, &str)]) -> Headers {
        Headers {
            fields: fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Headers::default()
        }
    }
    #[test]
    fn last_modified_is_an_identity_only_when_the_standard_allows_it() {
        let old = "Mon, 02 Nov 2026 10:00:00 GMT";
        let date = ("date", "Tue, 03 Nov 2026 10:00:00 GMT");
        assert_eq!(
            headers(&[("last-modified", old), date]).validator(),
            Some(format!("lm:{old}"))
        );
        // A strong ETag always wins; a weak one does not hide a strong date.
        assert_eq!(
            headers(&[("etag", "\"a\""), ("last-modified", old), date]).validator(),
            Some("\"a\"".into())
        );
        assert_eq!(
            headers(&[("etag", "W/\"a\""), ("last-modified", old), date]).validator(),
            Some(format!("lm:{old}"))
        );
        for unsafe_fields in [
            vec![("last-modified", date.1), date],
            vec![("last-modified", old)],
            vec![("last-modified", "yesterday"), date],
            vec![("etag", "W/\"a\""), date],
            vec![date],
        ] {
            assert_eq!(headers(&unsafe_fields).validator(), None);
        }
    }
    #[test]
    fn a_split_response_keeps_its_prefix_and_never_writes_into_the_taken_tail() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("split.bin");
        std::fs::write(&path, vec![9u8; 3 * RECOVERY_BLOCK as usize]).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let mut receiver = Receiver::new(
            Mode::Range {
                offset: 0,
                length: 3 * RECOVERY_BLOCK,
                total: 3 * RECOVERY_BLOCK,
                validator: "\"a\"".into(),
            },
            Some(Arc::new(file)),
            Arc::new(AtomicBool::new(false)),
        );
        for line in [
            b"HTTP/1.1 206 Partial Content\r\n".as_slice(),
            b"Content-Range: bytes 0-3145727/3145728\r\n",
            b"ETag: \"a\"\r\n",
            b"\r\n",
        ] {
            assert!(receiver.header(line));
        }
        receiver.cap = Some(RECOVERY_BLOCK);
        let data = vec![1u8; RECOVERY_BLOCK as usize + 5000];
        assert_eq!(receiver.write(&data).unwrap(), RECOVERY_BLOCK as usize);
        assert_eq!(receiver.write(&data).unwrap(), 0);
        assert_eq!((receiver.bytes, receiver.error), (RECOVERY_BLOCK, None));
        assert_eq!(receiver.completed.len(), 1);
        let saved = std::fs::read(&path).unwrap();
        assert!(saved[..RECOVERY_BLOCK as usize].iter().all(|b| *b == 1));
        assert!(saved[RECOVERY_BLOCK as usize..].iter().all(|b| *b == 9));
    }
    #[test]
    fn range_bounds_are_checked() {
        assert_eq!(parse_range("bytes 10-19/20"), Some((10, 19, 20)));
        for value in [
            "bytes 20-19/30",
            "bytes 0-20/20",
            "bytes */20",
            "bytes 0-0/*",
            "bytes 0-18446744073709551616/20",
        ] {
            assert!(parse_range(value).is_none());
        }
    }
    #[test]
    fn rejects_changed_identity_before_accepting_body() {
        let mut receiver = Receiver::new(
            Mode::Range {
                offset: 0,
                length: 2,
                total: 2,
                validator: "\"a\"".into(),
            },
            None,
            Arc::new(AtomicBool::new(false)),
        );
        for line in [
            b"HTTP/1.1 206 Partial Content\r\n".as_slice(),
            b"Content-Range: bytes 0-1/2\r\n",
            b"ETag: \"b\"\r\n",
        ] {
            assert!(receiver.header(line));
        }
        assert!(!receiver.header(b"\r\n"));
        assert_eq!(receiver.error, Some("resource_changed"));
        assert_eq!(receiver.bytes, 0);
    }
    #[test]
    fn ignored_range_cannot_be_written_at_an_offset() {
        let mut receiver = Receiver::new(
            Mode::Range {
                offset: 100,
                length: 10,
                total: 200,
                validator: "\"a\"".into(),
            },
            None,
            Arc::new(AtomicBool::new(false)),
        );
        assert!(receiver.header(b"HTTP/1.1 200 OK\r\n"));
        assert!(!receiver.header(b"\r\n"));
        assert_eq!(receiver.error, Some("range_ignored"));
    }
}
