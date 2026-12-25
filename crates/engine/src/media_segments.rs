//! Fetch many small media segments over a few reused connections.
//!
//! A segment is too small to resume, so it is received whole, written, flushed and
//! recorded by one writer in small groups. Anything larger, or anything that needs
//! the ordinary recovery path, is left for the journalled engine.
use crate::{
    Engine, RunOptions, Store,
    engine::transient_delay,
    hash::Sha256,
    platform,
    transport::{self, Mode, Receiver, Throttled},
};
use anyhow::{Context, Result, bail};
use curl::multi::Easy2Handle;
use rusqlite::params;
use std::{
    collections::{HashMap, VecDeque},
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver as Inbox, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

/// Larger bodies gain from parallel ranges and must not sit in memory.
pub(crate) const SEGMENT_LIMIT: u64 = 8 * 1024 * 1024;
/// What browsers open to one host for the same work.
const CONNECTIONS: usize = 6;
const ATTEMPTS: u32 = 4;
const GROUP: usize = 16;

/// Bytes the database does not know about yet.
#[derive(Default)]
pub(crate) struct Progress {
    pub received: AtomicU64,
    pub speed: AtomicU64,
}

struct Segment {
    id: String,
    url: String,
    staging: PathBuf,
    destination: PathBuf,
    public_only: bool,
    context: Option<crate::request_context::RequestContext>,
    attempt: u32,
    redirects: u32,
    ready: Instant,
}
struct Body {
    segment: Segment,
    bytes: Vec<u8>,
}
struct Stored {
    segment: Segment,
    size: u64,
    digest: String,
    file_id: String,
}

/// Components the pool can take. A one-use link or an interrupted publication
/// keeps the ordinary path.
fn pending(store: &Store, ids: &[String]) -> Result<VecDeque<Segment>> {
    let mut queue = VecDeque::new();
    for id in ids {
        let job = store.get(id)?;
        if job.state == "media_component" && job.replayable && job.durable == 0 {
            queue.push_back(Segment {
                context: store.capture_context(id)?,
                id: job.id,
                url: job.url,
                staging: job.staging,
                destination: job.destination,
                public_only: job.public_only,
                attempt: 0,
                redirects: 0,
                ready: Instant::now(),
            });
        }
    }
    Ok(queue)
}

pub(crate) fn fetch(
    engine: &Engine,
    ids: &[String],
    options: &RunOptions,
    progress: &Progress,
) -> Result<()> {
    let queue = pending(&engine.store, ids)?;
    if queue.len() < 2 {
        return Ok(());
    }
    let writer_store = Store::open(&engine.store.directory)?;
    let (sender, inbox) = sync_channel::<Body>(4);
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || write(&writer_store, &inbox, progress));
        let result = receive(engine, queue, options, progress, &sender);
        drop(sender);
        let written = writer
            .join()
            .map_err(|_| anyhow::anyhow!("storage_worker_failed"))?;
        progress.speed.store(0, Ordering::Relaxed);
        progress.received.store(0, Ordering::Relaxed);
        // Finished segments are saved even when the download itself stops.
        written.and(result)
    })
}

fn receive(
    engine: &Engine,
    mut queue: VecDeque<Segment>,
    options: &RunOptions,
    progress: &Progress,
    writer: &SyncSender<Body>,
) -> Result<()> {
    let public_only = queue.iter().any(|segment| segment.public_only);
    let client = engine.client(public_only)?;
    let slots = options.connections.clamp(1, CONNECTIONS);
    let speed = options.speed_limit_bytes.div_ceil(slots as u64);
    let mut active: HashMap<usize, (Easy2Handle<Receiver>, Segment)> = HashMap::new();
    let mut waiting: Option<Body> = None;
    let mut rejected: Option<Throttled> = None;
    let mut token = 0usize;
    let mut admission_at = Instant::now();
    let mut done = 0u64;
    let (mut sampled, mut seen, mut rate) = (Instant::now(), 0u64, 0f64);
    while !queue.is_empty() || !active.is_empty() || waiting.is_some() {
        if options.stop.load(Ordering::Relaxed) {
            bail!("transfer_interrupted");
        }
        // One finished body waits here while the disk catches up; new requests wait too.
        if let Some(body) = waiting.take() {
            match writer.try_send(body) {
                Ok(()) => {}
                Err(TrySendError::Full(body)) => waiting = Some(body),
                Err(TrySendError::Disconnected(_)) => bail!("storage_write_failed"),
            }
        }
        while waiting.is_none()
            && rejected.is_none()
            && active.len() < slots
            && Instant::now() >= admission_at
        {
            let Some(index) = queue.iter().position(|s| s.ready <= Instant::now()) else {
                break;
            };
            let segment = queue.remove(index).expect("known segment");
            let mut easy = transport::handle_context(
                &segment.url,
                Mode::Sequential,
                None,
                options.stop.clone(),
                speed,
                segment.public_only,
                segment.context.as_ref(),
            )?;
            easy.get_mut().memory = Some(Vec::new());
            if let Some(version) = options.http_version {
                easy.http_version(version)?;
            }
            if engine.store.origin_slowed(&segment.url)? {
                admission_at = Instant::now() + engine.store.admit_request(&segment.url)?;
            }
            token += 1;
            let mut handle = client.add2(easy)?;
            handle.set_token(token)?;
            active.insert(token, (handle, segment));
        }
        if active.is_empty()
            && let Some(event) = rejected.take()
        {
            return Err(event.into());
        }
        client.perform()?;
        let partial: u64 = active.values().map(|(h, _)| h.get_ref().bytes).sum();
        if sampled.elapsed() >= Duration::from_millis(250) {
            let now = (done + partial).max(seen);
            let sample = (now - seen) as f64 / sampled.elapsed().as_secs_f64();
            rate = if rate == 0. {
                sample
            } else {
                rate * 0.75 + sample * 0.25
            };
            progress.speed.store(rate as u64, Ordering::Relaxed);
            (sampled, seen) = (Instant::now(), now);
        }
        let mut results = Vec::new();
        client.messages(|message| {
            if let Some(result) = message.result()
                && let Ok(token) = message.token()
            {
                results.push((token, result));
            }
        });
        for (token, result) in results {
            let (handle, mut segment) = active.remove(&token).context("unknown_transfer_token")?;
            let mut easy = client.remove2(handle)?;
            let receiver = easy.get_mut();
            let status = receiver.headers.status;
            if receiver.error.is_none() && matches!(status, 301 | 302 | 303 | 307 | 308) {
                segment.url = redirect(&segment.url, &receiver.headers)?;
                segment.redirects += 1;
                if segment.redirects > 5 {
                    bail!("too_many_redirects");
                }
                queue.push_front(segment);
                continue;
            }
            let code = result.as_ref().err().map(|e| e.code());
            let complete = receiver.error.is_none()
                && code.is_none()
                && receiver
                    .headers
                    .length()
                    .is_none_or(|n| n == receiver.bytes);
            if complete {
                let bytes = receiver.memory.take().unwrap_or_default();
                done += bytes.len() as u64;
                progress
                    .received
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                let body = Body { segment, bytes };
                if waiting.is_none() {
                    match writer.try_send(body) {
                        Ok(()) => {}
                        Err(TrySendError::Full(body)) => waiting = Some(body),
                        Err(TrySendError::Disconnected(_)) => bail!("storage_write_failed"),
                    }
                } else {
                    // Rare: two bodies finished together. Fetching one again is
                    // cheaper than holding an unbounded number in memory.
                    writer
                        .send(waiting.replace(body).expect("body was waiting"))
                        .map_err(|_| anyhow::anyhow!("storage_write_failed"))?;
                }
                continue;
            }
            match receiver.error {
                // Left in place for the journalled engine, which resumes large files.
                Some("segment_too_large") => {}
                Some("transfer_interrupted") => bail!("transfer_interrupted"),
                Some("server_throttled") => {
                    let mut event = Throttled::response(&segment.url, &receiver.headers);
                    event.delay = Some(engine.store.hold_origin(&segment.url, &event)?);
                    event.paced = true;
                    rejected = Some(event);
                    queue.push_front(segment);
                }
                Some("server_unavailable") | None => {
                    if code.is_some_and(|c| matches!(c, 35 | 51 | 58 | 60 | 77)) {
                        return Err(failed(&engine.store, &segment, "tls_verification_failed"));
                    }
                    segment.attempt += 1;
                    if segment.attempt > ATTEMPTS {
                        rejected = Some(if status == 0 {
                            Throttled::unreachable(&segment.url)
                        } else {
                            Throttled::response(&segment.url, &receiver.headers)
                        });
                    }
                    segment.ready = Instant::now() + transient_delay(segment.attempt);
                    queue.push_back(segment);
                }
                Some(code) => return Err(failed(&engine.store, &segment, code)),
            }
        }
        if waiting.is_some() {
            std::thread::sleep(Duration::from_millis(5));
        } else if active.is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        } else if active.len() >= slots || queue.is_empty() || Instant::now() < admission_at {
            client.poll(&mut [], Duration::from_millis(100))?;
        } else {
            client.poll(&mut [], Duration::from_millis(20))?;
        }
    }
    Ok(())
}

fn failed(store: &Store, segment: &Segment, code: &'static str) -> anyhow::Error {
    let _ = store.state(&segment.id, "failed", Some(code));
    anyhow::anyhow!("media_component_failed")
}

fn redirect(current: &str, headers: &transport::Headers) -> Result<String> {
    let current = platform::checked_url(current)?;
    let next = current.join(
        headers
            .fields
            .get("location")
            .context("redirect_without_location")?,
    )?;
    platform::checked_url(next.as_str())?;
    if current.scheme() == "https" && next.scheme() != "https" {
        bail!("insecure_redirect");
    }
    Ok(next.into())
}

/// Write bodies as they arrive and record them in groups, so a long playlist does
/// not cost several durable commits for every segment.
fn write(store: &Store, inbox: &Inbox<Body>, progress: &Progress) -> Result<()> {
    let mut group: Vec<Stored> = Vec::new();
    loop {
        let open = match inbox.recv_timeout(Duration::from_millis(250)) {
            Ok(body) => {
                group.push(save(body)?);
                if group.len() < GROUP {
                    continue;
                }
                true
            }
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => false,
        };
        if !group.is_empty() {
            let bytes: u64 = group.iter().map(|s| s.size).sum();
            record(store, &group)?;
            progress.received.fetch_sub(bytes, Ordering::Relaxed);
            group.clear();
        }
        if !open {
            return Ok(());
        }
    }
}

fn save(body: Body) -> Result<Stored> {
    let Body { segment, bytes } = body;
    let mut file = std::fs::File::create(&segment.staging).context("storage_write_failed")?;
    file.write_all(&bytes).context("storage_write_failed")?;
    file.sync_all().context("storage_write_failed")?;
    Ok(Stored {
        size: bytes.len() as u64,
        digest: Sha256::of(&bytes),
        file_id: platform::file_id(&file)?,
        segment,
    })
}

/// The ordinary publication protocol for a group: a durable intent, a rename that
/// never replaces a file, then completion. A crash between them is finished by the
/// same recovery that protects single files.
fn record(store: &Store, group: &[Stored]) -> Result<()> {
    let tx = store.write_transaction()?;
    for item in group {
        tx.execute(
            "UPDATE jobs SET state='publishing',requested='run',generation=generation+1,total=?2,actual_sha256=?3,publication_file_id=?4 WHERE id=?1",
            params![item.segment.id, item.size, item.digest, item.file_id],
        )?;
        tx.execute("INSERT INTO request_attempts(job_id,generation,offset,length,started,total_failures) VALUES(?1,0,0,-1,?2,?3) ON CONFLICT(job_id,generation,offset,length) DO UPDATE SET started=started+excluded.started,total_failures=total_failures+excluded.total_failures",
            params![item.segment.id, item.segment.attempt + 1, item.segment.attempt])?;
    }
    tx.commit()?;
    crate::fault::point("after_segment_intent");
    for item in group {
        platform::publish(&item.segment.staging, &item.segment.destination)?;
    }
    let tx = store.write_transaction()?;
    for item in group {
        tx.execute(
            "UPDATE jobs SET state='completed',durable=total,received=total,speed=0,eta=NULL,error=NULL WHERE id=?1",
            [&item.segment.id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

impl Store {
    /// Create every component of one media download in a single transaction.
    pub(crate) fn insert_components(
        &self,
        parent: &str,
        workspace: &std::path::Path,
        sources: &[(String, Option<crate::request_context::RequestContext>)],
        public_only: bool,
        replayable: bool,
    ) -> Result<Vec<String>> {
        let workspace = workspace
            .canonicalize()
            .context("destination_folder_missing")?;
        let tx = self.write_transaction()?;
        let mut ids = Vec::with_capacity(sources.len());
        {
            let mut jobs = tx.prepare("INSERT INTO jobs(id,source,display_url,destination,staging,replayable,public_only,created,state,requested) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'media_component','paused')")?;
            let mut policies = tx.prepare("INSERT INTO policies(job_id) VALUES(?1)")?;
            let mut origins = tx.prepare("INSERT INTO job_origins VALUES(?1,?2)")?;
            let mut components = tx.prepare("INSERT INTO media_components VALUES(?1,?2)")?;
            let mut contexts = tx.prepare("INSERT INTO request_context VALUES(?1,?2)")?;
            for (index, (source, context)) in sources.iter().enumerate() {
                let url = platform::checked_url(source)?;
                let id = uuid::Uuid::new_v4().to_string();
                let path = |name: String| {
                    workspace
                        .join(name)
                        .to_str()
                        .map(str::to_owned)
                        .context("non_unicode_path")
                };
                jobs.execute(params![
                    id,
                    platform::protect(url.as_str().as_bytes())?,
                    platform::display_url(&url),
                    path(format!("source-{index}.media"))?,
                    path(format!(".idmxl-{id}.part"))?,
                    replayable,
                    public_only,
                    crate::store::now()
                ])?;
                policies.execute([&id])?;
                origins.execute(params![id, url.origin().ascii_serialization()])?;
                components.execute(params![id, parent])?;
                if let Some(context) = context {
                    context.validate(url.as_str())?;
                    contexts.execute(params![
                        id,
                        platform::protect(&serde_json::to_vec(context)?)?
                    ])?;
                }
                ids.push(id);
            }
        }
        tx.commit()?;
        Ok(ids)
    }
}
