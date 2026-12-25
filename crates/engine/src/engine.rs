use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    fs::{File, OpenOptions},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use curl::multi::{Easy2Handle, Multi};

use crate::{
    Store,
    model::{Extent, Job, JobView},
    platform,
    transport::{self, Mode, Receiver},
};

const BLOCK: u64 = transport::RECOVERY_BLOCK;

#[derive(Clone)]
pub struct RunOptions {
    pub connections: usize,
    pub retries: u32,
    pub speed_limit_bytes: u64,
    pub adaptive: bool,
    pub metrics: Option<PathBuf>,
    /// Experimental request-span override. Recovery blocks remain one MiB.
    pub request_mib: Option<u8>,
    pub http_version: Option<curl::easy::HttpVersion>,
    pub recovery_timeout: Duration,
    pub wait_for_recovery: bool,
    pub stop: Arc<AtomicBool>,
}
impl Default for RunOptions {
    fn default() -> Self {
        Self {
            connections: 2,
            retries: 2,
            speed_limit_bytes: 0,
            adaptive: false,
            metrics: None,
            request_mib: None,
            http_version: None,
            recovery_timeout: Duration::from_secs(86400),
            wait_for_recovery: true,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

pub struct Engine {
    pub store: Store,
    // Shared by the scheduler's workers, so any of them can resume a retained job.
    sessions: Sessions,
    // Idle connections outlive one job. Browser-initiated requests are limited to
    // public addresses, so they never share a pool with explicit desktop jobs.
    clients: RefCell<[Option<Rc<Multi>>; 2]>,
}
pub(crate) type Sessions = Arc<Mutex<HashMap<String, TransferSession>>>;

// Only the owning process may reuse validation. The Windows staging handle
// denies writes/deletion for its entire lifetime, including cooldowns/yields.
// A separate job lease prevents another worker from changing its DB state
// while the profile-wide engine lock is released for other downloads.
pub(crate) struct TransferSession {
    _lease: File,
    range: Option<RangeSession>,
    used: Instant,
}

struct RangeSession {
    file: Arc<File>,
    job: Job,
    valid: HashMap<u64, Extent>,
    verifier: crate::verification::Verifier,
}

impl RangeSession {
    fn matches(&self, job: &Job) -> bool {
        cfg!(windows)
            && self.job.generation == job.generation
            && self.job.total == job.total
            && self.job.etag == job.etag
            && self.job.resolved_url == job.resolved_url
            && self.job.staging == job.staging
            && self
                .file
                .metadata()
                .is_ok_and(|m| Some(m.len()) == job.total)
    }
}

#[derive(Clone)]
struct Work {
    offset: u64,
    length: u64,
    attempt: u32,
    ready: Instant,
    accounted: u64,
}
impl Work {
    fn new(offset: u64, length: u64) -> Self {
        Self {
            offset,
            length,
            attempt: 0,
            ready: Instant::now(),
            accounted: 0,
        }
    }
}

struct Active {
    handle: Easy2Handle<Receiver>,
    task: Work,
    started: Instant,
    sampled: Instant,
    seen: u64,
    rate: f64,
}
impl Active {
    fn sample(&mut self) {
        let elapsed = self.sampled.elapsed().as_secs_f64();
        if elapsed >= 1. {
            let bytes = self.handle.get_ref().bytes;
            self.rate = (bytes - self.seen) as f64 / elapsed;
            self.seen = bytes;
            self.sampled = Instant::now();
        }
    }
}

/// Smallest piece worth another request, and the shortest wait worth avoiding.
const SPLIT_BLOCKS: u64 = 4;
const SPLIT_SECONDS: f64 = 3.;

/// How much of a response its own connection should keep when an idle one can
/// take the rest. A silent connection keeps only the block it is receiving.
fn split_point(received_blocks: u64, length: u64, rate: f64, age: Duration) -> Option<u64> {
    let remaining = length.checked_sub(received_blocks)?;
    if remaining < SPLIT_BLOCKS * BLOCK || age < Duration::from_millis(1500) {
        return None;
    }
    if rate < 1. {
        return (age >= Duration::from_secs(5)).then_some(received_blocks + BLOCK);
    }
    (remaining as f64 / rate >= SPLIT_SECONDS)
        .then(|| received_blocks + (remaining / 2).next_multiple_of(BLOCK))
}

/// Controls are a database read; a short interval keeps them responsive without
/// a query for every network wakeup.
struct StopCheck {
    last: Option<Instant>,
}
impl StopCheck {
    fn check(&mut self, engine: &Engine, id: &str, options: &RunOptions) -> Result<bool> {
        if options.stop.load(Ordering::Relaxed) {
            return Ok(true);
        }
        if self
            .last
            .is_some_and(|last| last.elapsed() < Duration::from_millis(50))
        {
            return Ok(false);
        }
        self.last = Some(Instant::now());
        engine.should_stop(id, options)
    }
}

struct Meter {
    last: Instant,
    bytes: u64,
    speed: f64,
}
impl Meter {
    fn new(bytes: u64) -> Self {
        Self {
            last: Instant::now(),
            bytes,
            speed: 0.,
        }
    }
    fn update(&mut self, store: &Store, id: &str, received: u64, total: Option<u64>) -> Result<()> {
        let elapsed = self.last.elapsed();
        if elapsed < Duration::from_millis(250) {
            return Ok(());
        }
        let sample = received.saturating_sub(self.bytes) as f64 / elapsed.as_secs_f64();
        // A quarter-second sample is mostly burst noise; about a second of memory
        // keeps the displayed speed and time remaining readable.
        self.speed = if self.speed == 0. {
            sample
        } else {
            self.speed * 0.75 + sample * 0.25
        };
        store.progress(id, received, self.speed as u64, total)?;
        self.last = Instant::now();
        self.bytes = received;
        Ok(())
    }
}

impl Engine {
    pub fn new(store: Store) -> Self {
        Self::sharing(store, Sessions::default())
    }
    pub(crate) fn sharing(store: Store, sessions: Sessions) -> Self {
        Self {
            store,
            sessions,
            clients: RefCell::default(),
        }
    }
    pub(crate) fn sessions(&self) -> Sessions {
        self.sessions.clone()
    }
    fn retained(&self) -> MutexGuard<'_, HashMap<String, TransferSession>> {
        // Entries are only inserted or removed whole, so a panic cannot leave one half-built.
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn client(&self, public_only: bool) -> Result<Rc<Multi>> {
        let slot = &mut self.clients.borrow_mut()[usize::from(public_only)];
        if slot.is_none() {
            *slot = Some(Rc::new(transport::client()?));
        }
        Ok(slot.clone().expect("client was just created"))
    }

    pub(crate) fn prune_sessions(&self) {
        self.retained().retain(|id, _| {
            let parent_running = self.store.db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM media_components c JOIN jobs p ON p.id=c.parent_id WHERE c.job_id=?1 AND (p.requested IN ('paused','canceled') OR p.state IN ('failed','completed','canceled')))",
                [id], |r| r.get::<_, bool>(0)).unwrap_or(false);
            parent_running && self.store.get(id).is_ok_and(|j| {
                matches!(j.state.as_str(), "waiting" | "queued" | "paused")
                    && matches!(j.requested.as_str(), "run" | "queued")
            })
        });
    }

    pub(crate) fn release_sessions(&self) {
        self.retained().clear();
    }

    /// Reconcile active states whose transfer process is gone.
    pub fn reconcile(&self) -> Result<()> {
        self.store.recover_active()
    }

    pub fn run(&self, id: &str, options: RunOptions) -> Result<JobView> {
        if !(1..=8).contains(&options.connections)
            || options.retries > 5
            || options.request_mib.is_some_and(|n| !(1..=32).contains(&n))
            || options.recovery_timeout.is_zero()
            || options.recovery_timeout > Duration::from_secs(604800)
        {
            bail!("invalid_transfer_options");
        }
        if options.metrics.is_some() && self.store.is_media(id)? {
            bail!("media_metrics_unsupported");
        }
        let mut metrics = crate::performance::Metrics::new(options.metrics.as_deref())?;
        let result = (|| {
            let mut recovering = false;
            loop {
                let current = self.store.get(id)?;
                if recovering {
                    if current.state == "completed" {
                        return self.store.view(id);
                    }
                    if current.state == "failed" {
                        bail!("{}", current.error.as_deref().unwrap_or("transfer_failed"));
                    }
                    if options.stop.load(Ordering::Relaxed)
                        || matches!(current.requested.as_str(), "paused" | "canceled")
                    {
                        let state = if current.requested == "canceled" {
                            "canceled"
                        } else {
                            "paused"
                        };
                        self.store.state(id, state, None)?;
                        return self.store.view(id);
                    }
                    if current
                        .policy
                        .deadline
                        .is_some_and(|n| crate::store::now() >= n)
                    {
                        self.store.request(id, "paused")?;
                        return self.store.view(id);
                    }
                    if self.store.expire_recovery(id, options.recovery_timeout)? {
                        bail!("recovery_timed_out");
                    }
                    if current
                        .retry_not_before
                        .is_some_and(|n| n > crate::store::now())
                    {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                }
                // Transfers share this lock, each owning its own job lease. Upgrades
                // and backups take it exclusively, so they still need an idle engine.
                let lock = self.store.lock_file("engine.lock")?;
                if let Err(error) = fs2::FileExt::try_lock_shared(&lock) {
                    if recovering {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                    return Err(error).context("engine_busy");
                }
                self.store.recover_active()?;
                if self.store.get(id)?.state == "failed" {
                    self.store.reset_retry_budget(id)?;
                }
                let view = self.run_locked_with_metrics(id, &options, &mut metrics)?;
                drop(lock);
                if view.state != "waiting" || !options.wait_for_recovery {
                    return Ok(view);
                }
                recovering = true;
            }
        })();
        let status = result
            .as_ref()
            .map(|v| v.state.as_str())
            .unwrap_or("failed");
        if metrics.finish(status).is_err() {
            eprintln!("performance_report_write_failed");
        }
        self.prune_sessions();
        result
    }

    pub(crate) fn run_locked(&self, id: &str, options: RunOptions) -> Result<JobView> {
        let mut metrics = crate::performance::Metrics::new(None)?;
        self.run_locked_with_metrics(id, &options, &mut metrics)
    }
    fn run_locked_with_metrics(
        &self,
        id: &str,
        options: &RunOptions,
        metrics: &mut crate::performance::Metrics,
    ) -> Result<JobView> {
        self.prune_sessions();
        let cached = self.retained().remove(id);
        let mut session = if let Some(session) = cached {
            session
        } else {
            self.store.get(id)?;
            TransferSession {
                _lease: self.store.job_lease(id)?,
                range: None,
                used: Instant::now(),
            }
        };
        let result = self.execute_locked(id, options, metrics, &mut session);
        if result.is_ok()
            && self.store.get(id).is_ok_and(|j| {
                matches!(j.state.as_str(), "waiting" | "paused") && j.requested == "run"
            })
        {
            session.used = Instant::now();
            let mut sessions = self.retained();
            // Bound open handles and verification workers when many origins wait.
            if sessions.len() >= 8
                && let Some(oldest) = sessions
                    .iter()
                    .min_by_key(|(_, s)| s.used)
                    .map(|(id, _)| id.clone())
            {
                sessions.remove(&oldest);
            }
            sessions.insert(id.to_owned(), session);
        } else if result.as_ref().is_ok_and(|view| view.state == "completed") {
            // Nothing runs a finished job again; do not leave one lock file each.
            drop(session);
            let _ = std::fs::remove_file(self.store.job_lease_path(id));
        }
        result
    }

    fn execute_locked(
        &self,
        id: &str,
        options: &RunOptions,
        metrics: &mut crate::performance::Metrics,
        session: &mut TransferSession,
    ) -> Result<JobView> {
        let job = self.store.get(id)?;
        self.store.capture_runnable(id)?;
        if job.state == "preparing_media" {
            bail!("media_preparation_incomplete");
        }
        if job.state == "completed" {
            return self.store.view(id);
        }
        if job.state == "canceled" {
            bail!("job_canceled");
        }
        if options.metrics.is_some() && self.store.is_media(id)? {
            bail!("media_metrics_unsupported");
        }
        if job.state == "publishing" {
            return self.recover_publication(&job);
        }
        let explicit_retry = self.store.consume_retry_override(id)?;
        if self.store.retry_deadline(&job.url)?.is_some() && !explicit_retry {
            if job.state == "waiting" {
                return self.store.view(id);
            }
            bail!("server_retry_pending");
        }
        if !self.store.begin(id, &job.state, &job.requested)? {
            return self.store.view(id);
        }
        match self.transfer(id, options, metrics, session) {
            Ok(()) => self.store.view(id),
            Err(error) => {
                let canceled =
                    options.stop.load(Ordering::Relaxed) || self.store.requested(id)? != "run";
                if !canceled
                    && (job.replayable || self.store.is_media(id)?)
                    && let Some(throttle) = error.downcast_ref::<transport::Throttled>()
                {
                    match self
                        .store
                        .schedule_recovery(id, throttle, options.recovery_timeout)
                    {
                        Ok((deadline, attempt)) => {
                            metrics.recovery(deadline, attempt, throttle);
                            if metrics.snapshot("waiting").is_err() {
                                eprintln!("performance_report_write_failed");
                            }
                            return self.store.view(id);
                        }
                        Err(recovery) if recovery.to_string() == "recovery_timed_out" => {
                            self.store.state(id, "failed", Some("recovery_timed_out"))?;
                            return Err(recovery);
                        }
                        Err(recovery) => return Err(recovery),
                    }
                } else if let Some(throttle) = error.downcast_ref::<transport::Throttled>()
                    && let Some(delay) = throttle.delay
                {
                    self.store.defer_origin(&job.url, delay)?;
                    self.store.defer_origin(&throttle.url, delay)?;
                }
                let message = error.to_string();
                let safe = message.split(':').next().unwrap_or("transfer_failed");
                let known = [
                    "resource_changed",
                    "range_ignored",
                    "invalid_content_range",
                    "invalid_content_length",
                    "body_exceeds_lease",
                    "encoded_response_unsupported",
                    "http_request_failed",
                    "server_throttled",
                    "server_unavailable",
                    "retry_exhausted",
                    "transfer_transport_failed",
                    "storage_write_failed",
                    "insufficient_disk_space",
                    "digest_mismatch",
                    "destination_exists",
                    "staging_missing",
                    "staging_reparse_point",
                    "staging_truncated",
                    "publication_failed",
                    "attachment_metadata_failed",
                    "headers_too_large",
                    "duplicate_identity_header",
                    "unexpected_response",
                    "unexpected_partial_response",
                    "insecure_redirect",
                    "too_many_redirects",
                    "tls_verification_failed",
                    "probe_transport_failed",
                    "invalid_probe_response",
                    "transfer_interrupted",
                    "private_network_blocked",
                    "dns_resolution_failed",
                    "media_helper_missing",
                    "media_helper_untrusted",
                    "media_helper_failed",
                    "media_verification_failed",
                    "media_workspace_changed",
                    "media_component_failed",
                    "media_helper_timeout",
                    "media_helper_output_too_large",
                ];
                let code = if known.contains(&safe) {
                    safe
                } else {
                    "transfer_failed"
                };
                let current = self.store.get(id)?;
                if current.state == "publishing" {
                    self.store.state(id, "publishing", Some(code))?;
                } else if options.stop.load(Ordering::Relaxed) || self.store.requested(id)? != "run"
                {
                    let state = if self.store.requested(id)? == "canceled" {
                        "canceled"
                    } else {
                        "paused"
                    };
                    self.store.state(id, state, None)?;
                    return self.store.view(id);
                } else {
                    self.store.state(id, "failed", Some(code))?;
                }
                bail!("{code}")
            }
        }
    }

    fn transfer(
        &self,
        id: &str,
        options: &RunOptions,
        metrics: &mut crate::performance::Metrics,
        session: &mut TransferSession,
    ) -> Result<()> {
        if self.store.is_media(id)? {
            return crate::media::execute(self, id, options);
        }
        self.transfer_file(id, options, metrics, session)
    }

    fn transfer_file(
        &self,
        id: &str,
        options: &RunOptions,
        metrics: &mut crate::performance::Metrics,
        session: &mut TransferSession,
    ) -> Result<()> {
        let mut job = self.store.get(id)?;
        if job.destination.exists() {
            bail!("destination_exists");
        }
        let phase = Instant::now();
        let context = self.store.capture_context(id)?;
        let probe = if job.replayable {
            Some(self.probe_source(&job, options, context.as_ref())?)
        } else {
            None
        };
        metrics.probe_ms += crate::performance::milliseconds(phase);
        self.store.capture_identity(id, probe.as_ref())?;
        let one_response = format!("one_response:{id}");
        let ranged = probe.as_ref().is_some_and(|p| p.ranged)
            && !self.store.setting_bool(&one_response, false)?;
        metrics.sequential_reason = match &probe {
            _ if ranged => None,
            None => Some("one_use_link"),
            Some(p) if p.ranged => Some("inconsistent_ranges"),
            Some(_) => Some("no_range_or_validator"),
        };
        let resolved = probe
            .as_ref()
            .map(|p| p.resolved.as_str())
            .unwrap_or(&job.url)
            .to_owned();
        let total = probe.as_ref().and_then(|p| p.total);
        let etag = probe.as_ref().and_then(|p| p.etag.as_deref());
        let reuse = ranged
            && job.mode == "ranged"
            && job.total == total
            && job.etag.as_deref() == etag
            && job.resolved_url.as_deref() == Some(&resolved)
            && job.staging.exists();
        self.store.identity(
            id,
            total,
            etag,
            &resolved,
            if ranged { "ranged" } else { "sequential" },
            !reuse,
        )?;
        job = self.store.get(id)?;
        if !reuse || !session.range.as_ref().is_some_and(|s| s.matches(&job)) {
            session.range = None;
        }
        let file = if let Some(saved) = &session.range {
            saved.file.clone()
        } else if reuse {
            if platform::is_reparse(&job.staging)? {
                bail!("staging_reparse_point");
            }
            Arc::new(staging_options(false).open(&job.staging)?)
        } else {
            if job.staging.exists() {
                if platform::is_reparse(&job.staging)? {
                    bail!("staging_reparse_point");
                }
                std::fs::remove_file(&job.staging)?;
            }
            Arc::new(staging_options(true).open(&job.staging)?)
        };
        if let Some(total) = total {
            let needed = total.saturating_sub(job.durable);
            if fs2::available_space(job.destination.parent().context("invalid_destination")?)?
                < needed
            {
                bail!("insufficient_disk_space");
            }
        }
        let phase = Instant::now();
        let prior_validation = metrics.resume_validation_ms;
        let prior_verification = metrics.verification_tail_ms;
        let downloaded = if ranged {
            self.download_ranges(&job, file.clone(), options, metrics, &mut session.range)
        } else {
            self.download_sequential(&job, &resolved, file.clone(), options, metrics)
        };
        metrics.download_ms += (crate::performance::milliseconds(phase)
            - (metrics.resume_validation_ms - prior_validation)
            - (metrics.verification_tail_ms - prior_verification))
            .max(0.);
        // Some mirrors report different dates for the same file, and some servers
        // honour ranges only for the probe. Take the whole file from one response
        // instead of failing or mixing versions. A changed ETag is stronger
        // evidence that the file really was replaced, so that is still reported.
        let dated = etag.is_some_and(|v| v.starts_with(transport::DATE_VALIDATOR));
        if ranged
            && downloaded
                .as_ref()
                .is_err_and(|e| match e.to_string().as_str() {
                    "range_ignored" => true,
                    "resource_changed" | "invalid_content_range" => dated,
                    _ => false,
                })
            && !self.should_stop(id, options)?
        {
            self.store.set_flag(&one_response)?;
            session.range = None;
            drop(file);
            return self.transfer_file(id, options, metrics, session);
        }
        let verified = downloaded?;
        if self.should_stop(id, options)? {
            file.sync_all()?;
            let state = if self.store.requested(id)? == "canceled" {
                "canceled"
            } else {
                "paused"
            };
            self.store.state(id, state, None)?;
            return Ok(());
        }
        self.store.state(id, "verifying", None)?;
        let phase = Instant::now();
        file.sync_all()?;
        metrics.final_flush_ms = crate::performance::milliseconds(phase);
        let size = file.metadata()?.len();
        let phase = Instant::now();
        let digest = if let Some(digest) = verified {
            digest
        } else {
            platform::hash_extent(&file, 0, size)?
        };
        metrics.verification_tail_ms += crate::performance::milliseconds(phase);
        if job
            .expected_sha256
            .as_ref()
            .is_some_and(|expected| *expected != digest)
        {
            bail!("digest_mismatch");
        }
        if self.should_stop(id, options)? {
            let state = if self.store.requested(id)? == "canceled" {
                "canceled"
            } else {
                "paused"
            };
            self.store.state(id, state, None)?;
            return Ok(());
        }
        let phase = Instant::now();
        let file_id = platform::file_id(&file)?;
        self.store.publication_intent(id, size, &digest, &file_id)?;
        crate::fault::point("after_publication_intent");
        platform::mark_origin(&job.staging)?;
        crate::fault::point("after_origin_metadata");
        drop(file);
        platform::publish(&job.staging, &job.destination)?;
        crate::fault::point("after_rename");
        crate::fault::point("before_completion_commit");
        self.store.complete(id)?;
        metrics.publication_ms = crate::performance::milliseconds(phase);
        Ok(())
    }

    /// Retry brief trouble before deciding anything about the link. A job that has
    /// worked before then waits for its server; a new one reports the problem,
    /// because a mistyped address should not wait for a day.
    fn probe_source(
        &self,
        job: &Job,
        options: &RunOptions,
        context: Option<&crate::request_context::RequestContext>,
    ) -> Result<transport::Probe> {
        if let Some(at) = context.and_then(|c| c.not_before) {
            // Seconds, normally already spent choosing a location. Bounded, because
            // this comes from a website.
            let limit = Instant::now() + Duration::from_secs(60);
            while crate::store::now() < at && Instant::now() < limit {
                if self.should_stop(&job.id, options)? {
                    bail!("transfer_interrupted");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let client = self.client(job.public_only)?;
        for attempt in 1u32.. {
            let error = match transport::probe_with(
                &client,
                &job.url,
                options.stop.clone(),
                job.public_only,
                true,
                context,
            ) {
                Ok(probe) => return Ok(probe),
                Err(error) => error,
            };
            let Some(event) = error.downcast_ref::<transport::Throttled>() else {
                return Err(error);
            };
            if event.rate_limited() {
                return Err(error);
            }
            if attempt >= 3 {
                if job.resolved_url.is_none() {
                    bail!("{}", event.code());
                }
                return Err(error);
            }
            let resume = Instant::now() + Duration::from_millis(300) * attempt * attempt;
            while Instant::now() < resume {
                if self.should_stop(&job.id, options)? {
                    bail!("transfer_interrupted");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        unreachable!("the probe loop always returns")
    }

    fn download_ranges(
        &self,
        job: &Job,
        file: Arc<File>,
        options: &RunOptions,
        metrics: &mut crate::performance::Metrics,
        saved: &mut Option<RangeSession>,
    ) -> Result<Option<String>> {
        let context = self.store.capture_context(&job.id)?;
        let phase = Instant::now();
        let total = job.total.context("missing_range_length")?;
        let completed = self.store.extents(&job.id, job.generation)?;
        let cached = saved.take().filter(|s| {
            s.matches(job)
                && completed.len() == s.valid.len()
                && completed.iter().all(|e| s.valid.get(&e.offset) == Some(e))
        });
        let (mut valid, verifier) = if let Some(session) = cached {
            metrics.validation_reuses += 1;
            metrics.validation_reused_bytes += completed.iter().map(|e| e.length).sum::<u64>();
            (session.valid, session.verifier)
        } else {
            let mut valid = HashMap::new();
            for extent in completed {
                metrics.resume_validated_bytes += extent.length;
                let expected_length = BLOCK.min(total.saturating_sub(extent.offset));
                let sound = extent.offset.is_multiple_of(BLOCK)
                    && extent.length == expected_length
                    && extent.length > 0
                    && platform::hash_extent(&file, extent.offset, extent.length)
                        .is_ok_and(|hash| hash == extent.digest);
                if sound {
                    valid.insert(extent.offset, extent);
                } else {
                    self.store.forget_extent(&job.id, extent.offset)?;
                }
            }
            file.set_len(total)?;
            let reader = File::open(&job.staging)?;
            if platform::file_id(&reader)? != platform::file_id(&file)? {
                bail!("staging_identity_mismatch");
            }
            let verifier = crate::verification::Verifier::new(reader);
            (valid, verifier)
        };
        metrics.resume_validation_ms += crate::performance::milliseconds(phase);
        let mut storage = crate::storage::Pipeline::new(
            &self.store,
            &job.id,
            job.generation,
            file.clone(),
            metrics.enabled(),
            total,
        )?;
        let mut prefix = 0;
        while prefix < total && valid.contains_key(&prefix) {
            prefix += BLOCK.min(total - prefix);
        }
        verifier.advance(prefix);
        let durable = self.store.get(&job.id)?.durable;
        let mut written = durable;
        let mut accepted = durable;
        let mut ending = VecDeque::new();
        let mut meter = Meter::new(durable);
        let mut stop = StopCheck { last: None };
        let mut pending: VecDeque<Work> = VecDeque::new();
        let mut cursor = 0;
        let client = self.client(job.public_only)?;
        let mut active: HashMap<usize, Active> = HashMap::new();
        let requested = if options.speed_limit_bytes > 0 {
            // Every connection needs at least one byte per second of the ceiling.
            options
                .connections
                .min(options.speed_limit_bytes.min(8) as usize)
        } else {
            options.connections
        };
        let mut token = 0usize;
        let source = job
            .resolved_url
            .as_deref()
            .context("missing_resolved_url")?;
        let mut connections = self.store.paced_connections(source, requested)?;
        let speed = if options.speed_limit_bytes > 0 {
            options.speed_limit_bytes / connections as u64
        } else {
            0
        };
        let mut adaptive = (options.adaptive && options.speed_limit_bytes == 0)
            .then(|| crate::adaptive::Controller::new(connections));
        let mut concurrency = adaptive.as_ref().map_or(connections, |t| t.limit());
        let mut sample_time = Instant::now();
        let mut sample_bytes = durable;
        let mut admission_at = Instant::now() + self.store.admission_wait(source)?;
        // Extra requests for a shorter tail are only polite to a relaxed origin.
        let mut splitting = !self.store.origin_slowed(source)?;
        let mut held: Option<transport::Throttled> = None;
        let request_limit = context.as_ref().and_then(|c| c.max_request_bytes);
        let outcome = (|| -> Result<()> {
            while cursor < total || !pending.is_empty() || !active.is_empty() || !ending.is_empty()
            {
                if stop.check(self, &job.id, options)? {
                    return Ok(());
                }
                // End markers must precede any retry data in the single writer
                // FIFO, so incomplete old buffers cannot overwrite a new lease.
                while let Some(token) = ending.front().copied() {
                    if !storage.end(token)? {
                        break;
                    }
                    ending.pop_front();
                }
                if !ending.is_empty() {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                while active.len() < concurrency && Instant::now() >= admission_at {
                    while cursor < total && valid.contains_key(&cursor) {
                        cursor += BLOCK.min(total - cursor);
                    }
                    let mut task = if let Some(index) =
                        pending.iter().position(|task| task.ready <= Instant::now())
                    {
                        pending.remove(index).expect("known retry index")
                    } else if cursor < total {
                        let mut span =
                            request_span(total, cursor, connections, options.request_mib);
                        if let Some(limit) = request_limit {
                            span = span.min((limit / BLOCK).max(1) * BLOCK);
                        }
                        let mut length = BLOCK.min(total - cursor);
                        while length < span
                            && cursor + length < total
                            && !valid.contains_key(&(cursor + length))
                        {
                            length += BLOCK.min(total - cursor - length);
                        }
                        let task = Work::new(cursor, length);
                        cursor += task.length;
                        task
                    } else if splitting
                        && pending.is_empty()
                        && let Some(task) = split_slowest(&mut active)
                    {
                        metrics.range_splits += 1;
                        task
                    } else {
                        break;
                    };
                    task.accounted = 0;
                    let phase = Instant::now();
                    self.store.start_range(
                        &job.id,
                        job.generation,
                        task.offset,
                        task.length,
                        options.retries,
                    )?;
                    metrics.request_accounting_ms += crate::performance::milliseconds(phase);
                    let mode = Mode::Range {
                        offset: task.offset,
                        length: task.length,
                        total,
                        validator: job.etag.clone().context("missing_range_validator")?,
                    };
                    let mut easy = transport::handle_context(
                        source,
                        mode,
                        Some(file.clone()),
                        options.stop.clone(),
                        speed,
                        job.public_only,
                        context.as_ref(),
                    )?;
                    easy.get_mut().instrument = metrics.enabled();
                    if let Some(version) = options.http_version {
                        easy.http_version(version)?;
                    }
                    token += 1;
                    easy.get_mut().storage = Some(storage.target(token, task.offset, task.length));
                    let mut handle = client.add2(easy)?;
                    metrics.requests += 1;
                    handle.set_token(token)?;
                    active.insert(
                        token,
                        Active {
                            handle,
                            task,
                            started: Instant::now(),
                            sampled: Instant::now(),
                            seen: 0,
                            rate: 0.,
                        },
                    );
                    metrics.peak_connections = metrics.peak_connections.max(active.len());
                    admission_at = Instant::now() + self.store.admit_request(source)?;
                }
                if storage.ready() {
                    for lease in active.values_mut() {
                        if lease.handle.get_ref().disk_paused {
                            lease.handle.get_mut().disk_paused = false;
                            lease.handle.unpause_write()?;
                        }
                    }
                }
                client.perform()?;
                for lease in active.values_mut() {
                    let blocks = lease.handle.get_ref().block_bytes;
                    accepted += blocks.saturating_sub(lease.task.accounted);
                    lease.task.accounted = blocks;
                    lease.sample();
                }
                for event in storage.events() {
                    let crate::storage::Event::Written(extent) = event;
                    written += extent.length;
                    valid.insert(extent.offset, extent);
                }
                while prefix < total && valid.contains_key(&prefix) {
                    prefix += BLOCK.min(total - prefix);
                }
                verifier.advance(prefix);
                // Accepted complete blocks include queued data; partial blocks do not.
                let partial: u64 = active
                    .values()
                    .map(|lease| lease.handle.get_ref().bytes - lease.handle.get_ref().block_bytes)
                    .sum();
                let received = accepted.saturating_add(partial).min(total);
                if received > durable {
                    metrics.first_byte();
                }
                if let Some(controller) = adaptive.as_mut()
                    && sample_time.elapsed() >= Duration::from_secs(1)
                {
                    controller.sample(
                        received.saturating_sub(sample_bytes) as f64
                            / sample_time.elapsed().as_secs_f64(),
                    );
                    concurrency = controller.limit().min(connections);
                    sample_time = Instant::now();
                    sample_bytes = received;
                }
                meter.update(&self.store, &job.id, received, Some(total))?;
                let mut results = Vec::new();
                client.messages(|message| {
                    if let Some(result) = message.result()
                        && let Ok(token) = message.token()
                    {
                        results.push((token, result));
                    }
                });
                // A shortened response is finished once its own blocks are in.
                let reported: HashSet<usize> = results.iter().map(|(token, _)| *token).collect();
                results.extend(
                    active
                        .iter()
                        .filter(|(token, lease)| {
                            let receiver = lease.handle.get_ref();
                            receiver.cap.is_some_and(|cap| receiver.bytes >= cap)
                                && !reported.contains(token)
                        })
                        .map(|(token, _)| (*token, Ok(()))),
                );
                for (token, result) in results {
                    let lease = active.remove(&token).context("unknown_transfer_token")?;
                    let mut task = lease.task;
                    let easy = client.remove2(lease.handle)?;
                    ending.push_back(token);
                    metrics.request(&easy);
                    let receiver = easy.get_ref();
                    metrics.response(receiver, task.attempt + 1, concurrency);
                    if receiver.headers.status == 206
                        && receiver.error.is_none()
                        && receiver.bytes == task.length
                    {
                        self.store.successful_request(source)?;
                        continue;
                    }
                    let code = result.as_ref().err().map(|e| e.code());
                    let error = receiver
                        .error
                        .or_else(|| {
                            let failure = result.as_ref().err()?;
                            Some(transport::transport_error(failure))
                        })
                        .unwrap_or("invalid_content_length");
                    // A fully written recovery block is immutable, even if a
                    // later part of this HTTP response was interrupted.
                    let kept = receiver.block_bytes.min(task.length);
                    task.offset += kept;
                    task.length -= kept;
                    let unreachable = error == "transfer_transport_failed"
                        && result
                            .as_ref()
                            .err()
                            .is_some_and(transport::connectivity_error);
                    if error == "server_throttled" {
                        // A server cooldown is not a permanent failure of these
                        // immutable recovery blocks.
                        self.store.record_throttle(
                            &job.id,
                            job.generation,
                            task.offset,
                            task.length,
                        )?;
                        let mut event = transport::Throttled::response(source, &receiver.headers);
                        splitting = false;
                        if let Some(controller) = adaptive.as_mut() {
                            controller.throttle();
                        }
                        if active.is_empty() && held.is_none() {
                            return Err(event.into());
                        }
                        // Other responses are still arriving. Dropping them would
                        // idle the line for the whole cooldown and resend their
                        // unfinished blocks, so only new requests wait.
                        let delay = self.store.hold_origin(&job.url, &event)?;
                        admission_at = admission_at.max(Instant::now() + delay);
                        connections = self.store.paced_connections(source, requested)?;
                        concurrency = adaptive.as_ref().map_or(connections, |t| t.limit());
                        event.paced = true;
                        metrics.throttle_holds += 1;
                        held = Some(event);
                        task.ready = admission_at;
                        pending.push_back(task);
                        continue;
                    }
                    if error == "server_unavailable" || unreachable {
                        self.store.record_throttle(
                            &job.id,
                            job.generation,
                            task.offset,
                            task.length,
                        )?;
                        if kept > 0 {
                            task.attempt = 0;
                        }
                        task.attempt += 1;
                        let advised = retry_after(&receiver.headers).unwrap_or_default();
                        if advised > Duration::from_secs(30)
                            || (active.is_empty() && task.attempt > options.retries.max(1) + 2)
                        {
                            return Err(if unreachable {
                                transport::Throttled::unreachable(source)
                            } else {
                                transport::Throttled::response(source, &receiver.headers)
                            }
                            .into());
                        }
                        if let Some(controller) = adaptive.as_mut() {
                            controller.back_off();
                            concurrency = controller.limit().min(connections);
                        }
                        task.ready = Instant::now() + advised.max(transient_delay(task.attempt));
                        pending.push_back(task);
                        continue;
                    }
                    if error == "range_ignored" && task.attempt < 3 {
                        self.store.record_throttle(
                            &job.id,
                            job.generation,
                            task.offset,
                            task.length,
                        )?;
                        task.attempt += 1;
                        task.ready = Instant::now() + transient_delay(task.attempt);
                        pending.push_back(task);
                        continue;
                    }
                    let retryable =
                        error == "transfer_transport_failed" && matches!(code, Some(18 | 52));
                    if error != "transfer_interrupted" {
                        // Charge the block where the response stopped. Later blocks
                        // were never reached; charging them would let a server that
                        // limits each connection exhaust a file that is progressing.
                        task.attempt = self.store.failed_range(
                            &job.id,
                            job.generation,
                            task.offset,
                            task.length.min(BLOCK),
                        )?;
                    }
                    if retryable && task.attempt <= options.retries {
                        if let Some(controller) = adaptive.as_mut() {
                            controller.back_off();
                            concurrency = controller.limit().min(connections);
                        }
                        task.ready = Instant::now() + transport_retry_delay(task.attempt);
                        pending.push_back(task);
                        continue;
                    }
                    bail!("{error}");
                }
                if let Some(event) = &held {
                    let remaining = admission_at.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        held = None;
                    } else if active.is_empty() && remaining > Duration::from_secs(5) {
                        // Nothing left to receive: let another job use the time.
                        let mut event = event.clone();
                        event.delay = Some(remaining);
                        return Err(event.into());
                    }
                }
                let next = if active.len() >= concurrency {
                    None
                } else {
                    let retry = pending.iter().map(|w| w.ready).min();
                    let fresh = (cursor < total).then_some(admission_at);
                    retry.into_iter().chain(fresh).min()
                }
                .map_or(Duration::from_millis(100), |at| {
                    at.max(admission_at)
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(100))
                });
                if next.is_zero() {
                    continue;
                }
                if active.is_empty() {
                    std::thread::sleep(next);
                } else if active.values().all(|a| a.handle.get_ref().disk_paused) {
                    std::thread::sleep(Duration::from_millis(2));
                } else {
                    // Unlike wait(), poll() really sleeps when a speed limit leaves
                    // no socket to watch.
                    client.poll(&mut [], next)?;
                }
            }
            Ok(())
        })();
        drop(active);
        let phase = Instant::now();
        let stats = storage.finish()?;
        metrics.storage_drain_ms += crate::performance::milliseconds(phase);
        metrics.storage_write_ms += stats.write_ms;
        metrics.storage_hash_ms += stats.hash_ms;
        metrics.storage_queue_peak_bytes =
            metrics.storage_queue_peak_bytes.max(stats.queue_peak_bytes);
        metrics.checkpoint_target_bytes = stats.checkpoint_target_bytes;
        metrics.checkpoint_interval_ms = stats.checkpoint_interval_ms;
        metrics.checkpoint_flush_ms += stats.flush_ms;
        metrics.checkpoint_commit_ms += stats.commit_ms;
        metrics.checkpoint_batches += stats.batches;
        metrics.checkpoint_blocks += stats.blocks;
        for event in storage.events() {
            let crate::storage::Event::Written(extent) = event;
            written += extent.length;
            valid.insert(extent.offset, extent);
        }
        while prefix < total && valid.contains_key(&prefix) {
            prefix += BLOCK.min(total - prefix);
        }
        verifier.advance(prefix);
        if outcome
            .as_ref()
            .is_err_and(|e| e.downcast_ref::<transport::Throttled>().is_some())
            || self.should_stop(&job.id, options)?
        {
            if cfg!(windows) && self.store.requested(&job.id)? == "run" {
                *saved = Some(RangeSession {
                    file,
                    job: job.clone(),
                    valid,
                    verifier,
                });
            }
            outcome?;
            return Ok(None);
        }
        outcome?;
        if prefix != total || written != total {
            bail!("verification_incomplete");
        }
        let phase = Instant::now();
        let digest = verifier.finish(total)?;
        metrics.verification_tail_ms += crate::performance::milliseconds(phase);
        Ok(Some(digest))
    }

    /// One response for the whole file. The digest is read back from disk while
    /// the response is still arriving, so no second pass follows the download.
    fn download_sequential(
        &self,
        job: &Job,
        url: &str,
        file: Arc<File>,
        options: &RunOptions,
        metrics: &mut crate::performance::Metrics,
    ) -> Result<Option<String>> {
        let mut resolved = url.to_owned();
        let context = self.store.capture_context(&job.id)?;
        let reader = File::open(&job.staging)?;
        if platform::file_id(&reader)? != platform::file_id(&file)? {
            bail!("staging_identity_mismatch");
        }
        let verifier = crate::verification::Verifier::new(reader);
        let client = self.client(job.public_only)?;
        for _ in 0..=5 {
            self.store
                .start_request(&job.id, job.generation, 0, -1, u32::MAX)?;
            let mut easy = transport::handle_context(
                &resolved,
                Mode::Sequential,
                Some(file.clone()),
                options.stop.clone(),
                options.speed_limit_bytes,
                job.public_only,
                context.as_ref(),
            )?;
            easy.get_mut().instrument = metrics.enabled();
            if let Some(version) = options.http_version {
                easy.http_version(version)?;
            }
            let handle = client.add2(easy)?;
            metrics.requests += 1;
            metrics.peak_connections = metrics.peak_connections.max(1);
            let mut meter = Meter::new(0);
            let mut stop = StopCheck { last: None };
            loop {
                if stop.check(self, &job.id, options)? {
                    return Ok(None);
                }
                let running = client.perform()?;
                let receiver = handle.get_ref();
                if receiver.headers.status == 200 && receiver.error.is_none() {
                    // The callback has already written these bytes to the file.
                    verifier.advance(receiver.bytes);
                    if receiver.bytes > 0 {
                        metrics.first_byte();
                    }
                    meter.update(
                        &self.store,
                        &job.id,
                        receiver.bytes,
                        receiver.headers.length(),
                    )?;
                }
                if running == 0 {
                    break;
                }
                client.poll(&mut [], Duration::from_millis(100))?;
            }
            let mut result = Ok(());
            client.messages(|message| {
                if let Some(r) = message.result() {
                    result = r;
                }
            });
            let mut easy = client.remove2(handle)?;
            metrics.request(&easy);
            let receiver = easy.get_mut();
            metrics.response(receiver, 1, 1);
            if let Some(error) = receiver.error {
                if matches!(error, "server_throttled" | "server_unavailable") {
                    self.store.record_throttle(&job.id, job.generation, 0, 0)?;
                    return Err(transport::Throttled::response(&resolved, &receiver.headers).into());
                }
                if error != "transfer_interrupted" {
                    self.store.failed_request(&job.id, job.generation, 0, -1)?;
                }
                bail!("{error}");
            }
            let status = receiver.headers.status;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let next = platform::checked_url(&resolved)?.join(
                    receiver
                        .headers
                        .fields
                        .get("location")
                        .context("redirect_without_location")?,
                )?;
                platform::checked_url(next.as_str())?;
                if platform::checked_url(&resolved)?.scheme() == "https" && next.scheme() != "https"
                {
                    bail!("insecure_redirect");
                }
                resolved = next.to_string();
                continue;
            }
            if let Err(error) = result {
                self.store.failed_request(&job.id, job.generation, 0, -1)?;
                let code = transport::transport_error(&error);
                // A reusable link can start over by itself, but each attempt costs
                // the whole file, so stop after the job's ordinary retry count.
                let attempts = self.store.recovery_info(&job.id)?.map_or(0, |r| r.1);
                if job.replayable
                    && code == "transfer_transport_failed"
                    && attempts < options.retries
                {
                    return Err(transport::Throttled::unreachable(&resolved).into());
                }
                bail!("{code}");
            }
            if status != 200
                || receiver
                    .headers
                    .length()
                    .is_some_and(|n| n != receiver.bytes)
            {
                bail!("invalid_content_length");
            }
            file.set_len(receiver.bytes)?;
            file.sync_all()?;
            let digest = receiver.digest();
            self.store.checkpoint(
                &job.id,
                job.generation,
                &Extent {
                    offset: 0,
                    length: receiver.bytes,
                    digest: digest.clone(),
                },
            )?;
            let phase = Instant::now();
            let verified = verifier.finish(receiver.bytes)?;
            metrics.verification_tail_ms += crate::performance::milliseconds(phase);
            if verified != digest {
                bail!("storage_write_failed");
            }
            return Ok(Some(verified));
        }
        bail!("too_many_redirects")
    }

    fn should_stop(&self, id: &str, options: &RunOptions) -> Result<bool> {
        Ok(options.stop.load(Ordering::Relaxed) || self.store.requested(id)? != "run")
    }

    fn recover_publication(&self, job: &Job) -> Result<JobView> {
        if job.destination.exists() {
            if platform::is_reparse(&job.destination)? {
                bail!("publication_identity_mismatch");
            }
            let file = File::open(&job.destination)?;
            let size = file.metadata()?.len();
            if job.publication_file_id.as_deref() != Some(platform::file_id(&file)?.as_str())
                || job.total != Some(size)
                || job.actual_sha256.as_deref()
                    != Some(platform::hash_extent(&file, 0, size)?.as_str())
            {
                bail!("publication_identity_mismatch");
            }
            self.store.complete(&job.id)?;
        } else if job.staging.exists() {
            if platform::is_reparse(&job.staging)? {
                bail!("staging_reparse_point");
            }
            let file = File::open(&job.staging)?;
            let size = file.metadata()?.len();
            if job.publication_file_id.as_deref() != Some(platform::file_id(&file)?.as_str())
                || job.total != Some(size)
                || job.actual_sha256.as_deref()
                    != Some(platform::hash_extent(&file, 0, size)?.as_str())
            {
                bail!("publication_identity_mismatch");
            }
            platform::mark_origin(&job.staging)?;
            drop(file);
            platform::publish(&job.staging, &job.destination)?;
            self.store.complete(&job.id)?;
        } else {
            bail!("publication_file_missing");
        }
        self.store.view(&job.id)
    }
}

fn retry_after(headers: &transport::Headers) -> Option<Duration> {
    server_delay(headers.fields.get("retry-after")?)
}

fn staging_options(create: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(create);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Independent verification readers are allowed; external writers and
        // deletion are excluded for the complete lifetime of this transfer.
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    options
}

fn request_span(total: u64, cursor: u64, connections: usize, override_mib: Option<u8>) -> u64 {
    if let Some(mib) = override_mib {
        return u64::from(mib) * BLOCK;
    }
    // Shrink toward the tail so a slow final lease cannot monopolize the work.
    let blocks = (total - cursor).div_ceil(BLOCK);
    // Large network leases do not change the one-MiB crash recovery blocks or
    // bounded writer buffers. Fewer requests also reduce per-origin throttling.
    let maximum = if total >= 512 * BLOCK { 128 } else { 16 };
    let minimum = if total >= 32 * BLOCK { 4 } else { 1 };
    (blocks.div_ceil((connections * 2) as u64)).clamp(minimum, maximum) * BLOCK
}

/// Give the longest remaining response's far half to an idle connection.
fn split_slowest(active: &mut HashMap<usize, Active>) -> Option<Work> {
    let (point, lease) = active
        .values_mut()
        .filter_map(|lease| {
            let received = lease.handle.get_ref().block_bytes;
            split_point(
                received,
                lease.task.length,
                lease.rate,
                lease.started.elapsed(),
            )
            .map(|point| {
                let wait = (lease.task.length - received) as f64 / lease.rate.max(1.);
                (wait, point, lease)
            })
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, point, lease)| (point, lease))?;
    let taken = Work::new(lease.task.offset + point, lease.task.length - point);
    lease.task.length = point;
    lease.handle.get_mut().cap = Some(point);
    Some(taken)
}

/// Half a second, doubling to thirty, with jitter so segments do not retry together.
pub(crate) fn transient_delay(attempt: u32) -> Duration {
    let base = 500u64 << attempt.saturating_sub(1).min(6);
    let jitter = (uuid::Uuid::new_v4().as_u128() % 250) as u64;
    Duration::from_millis(base.min(30_000) + jitter)
}

fn transport_retry_delay(attempt: u32) -> Duration {
    let ceiling = 200u128.checked_shl(attempt.min(5)).unwrap_or(6400);
    Duration::from_millis((uuid::Uuid::new_v4().as_u128() % ceiling) as u64)
}

pub(crate) fn server_delay(header: &str) -> Option<Duration> {
    if let Ok(seconds) = header.parse::<u64>() {
        Some(Duration::from_secs(seconds))
    } else {
        Some(
            httpdate::parse_http_date(header)
                .ok()?
                .duration_since(std::time::SystemTime::now())
                .unwrap_or_default(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn request_spans_shrink_at_tail_and_preserve_small_file_behavior() {
        assert_eq!(request_span(3 * BLOCK, 0, 4, None), BLOCK);
        assert_eq!(request_span(20 * BLOCK, 0, 4, None), 3 * BLOCK);
        assert_eq!(request_span(20 * BLOCK, 18 * BLOCK, 4, None), BLOCK);
        assert_eq!(request_span(1024 * BLOCK, 0, 4, None), 128 * BLOCK);
        assert_eq!(request_span(1024 * BLOCK, 1023 * BLOCK, 4, None), 4 * BLOCK);
        assert_eq!(request_span(1024 * BLOCK, 0, 4, Some(8)), 8 * BLOCK);
    }
    #[test]
    fn only_a_worthwhile_tail_is_split_on_a_recovery_block() {
        let old = Duration::from_secs(10);
        let mib = BLOCK as f64;
        // 64 MiB left at 1 MiB/s: hand over the far half.
        assert_eq!(
            split_point(0, 64 * BLOCK, mib, old),
            Some(32 * BLOCK),
            "half"
        );
        assert_eq!(split_point(BLOCK, 10 * BLOCK, mib, old), Some(6 * BLOCK));
        // Nearly finished, too small, or too new to judge.
        assert_eq!(split_point(0, 64 * BLOCK, 60. * mib, old), None);
        assert_eq!(split_point(0, 3 * BLOCK, 0., old), None);
        assert_eq!(split_point(0, 64 * BLOCK, 0., Duration::from_secs(1)), None);
        // A silent connection keeps only the block it is on.
        assert_eq!(split_point(5 * BLOCK, 64 * BLOCK, 0., old), Some(6 * BLOCK));
        // An uneven final length still splits on a block boundary.
        let point = split_point(0, 9 * BLOCK + 77, mib, old).unwrap();
        assert!(point.is_multiple_of(BLOCK) && point < 9 * BLOCK);
    }
    use crate::AddJob;
    #[test]
    fn server_retry_after_accepts_long_waits_and_dates() {
        assert_eq!(server_delay("5"), Some(Duration::from_secs(5)));
        assert_eq!(server_delay("3600"), Some(Duration::from_secs(3600)));
        assert!(server_delay("not a date").is_none());
        let soon = std::time::SystemTime::now() + Duration::from_secs(5);
        let delay = server_delay(&httpdate::fmt_http_date(soon)).unwrap();
        assert!(delay > Duration::from_secs(3) && delay <= Duration::from_secs(5));
    }
    #[test]
    fn publication_recovers_after_rename_before_database_commit() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("state")).unwrap();
        let job = store
            .add(AddJob {
                url: "http://example.test/file".into(),
                destination: root.path().join("result.bin"),
                replayable: false,
                expected_sha256: None,
            })
            .unwrap();
        let job = store.get(&job.id).unwrap();
        std::fs::write(&job.staging, b"complete").unwrap();
        let file = File::open(&job.staging).unwrap();
        let digest = platform::hash_extent(&file, 0, 8).unwrap();
        store
            .publication_intent(&job.id, 8, &digest, &platform::file_id(&file).unwrap())
            .unwrap();
        drop(file);
        platform::publish(&job.staging, &job.destination).unwrap();
        let result = Engine::new(store)
            .run(&job.id, RunOptions::default())
            .unwrap();
        assert_eq!(result.state, "completed");
    }
    #[test]
    fn publication_does_not_accept_an_unrelated_identical_file() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("state")).unwrap();
        let view = store
            .add(AddJob {
                url: "http://example.test/file".into(),
                destination: root.path().join("result.bin"),
                replayable: false,
                expected_sha256: None,
            })
            .unwrap();
        let job = store.get(&view.id).unwrap();
        std::fs::write(&job.staging, b"complete").unwrap();
        let file = File::open(&job.staging).unwrap();
        store
            .publication_intent(
                &job.id,
                8,
                &platform::hash_extent(&file, 0, 8).unwrap(),
                &platform::file_id(&file).unwrap(),
            )
            .unwrap();
        drop(file);
        std::fs::write(&job.destination, b"complete").unwrap();
        assert!(
            Engine::new(store)
                .run(&job.id, RunOptions::default())
                .is_err()
        );
        assert!(job.staging.exists());
    }
}
