use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use uuid::Uuid;

use crate::{
    model::{AddJob, Extent, Job, JobPolicy, JobView},
    platform,
};

pub struct Store {
    pub(crate) db: Connection,
    // Volatile progress/request-start counters use NORMAL. Critical recovery
    // always use the independent FULL connection above.
    progress_db: Connection,
    pub directory: PathBuf,
    files: std::cell::RefCell<SeenFiles>,
    _maintenance: std::fs::File,
}
/// Whether finished files are still there. A long history on a sleeping or
/// disconnected drive must not be checked again for every progress update.
#[derive(Default)]
struct SeenFiles(std::collections::HashMap<String, (std::time::Instant, bool)>);
impl SeenFiles {
    fn exists(&mut self, path: &str) -> bool {
        if let Some((checked, found)) = self.0.get(path)
            && checked.elapsed() < std::time::Duration::from_secs(5)
        {
            return *found;
        }
        let found = Path::new(path).is_file();
        if self.0.len() >= 2000 {
            self.0.clear();
        }
        self.0
            .insert(path.to_owned(), (std::time::Instant::now(), found));
        found
    }
}
pub const SCHEMA_VERSION: u32 = 8;
pub const DEFAULT_ACTIVE_DOWNLOADS: usize = 3;
pub const MAX_ACTIVE_DOWNLOADS: usize = 8;

impl Store {
    /// Acquire writer ownership before reading a value that this transaction
    /// will update. A deferred read-to-write upgrade can fail immediately in WAL
    /// mode even with busy_timeout when another connection commits first.
    pub(crate) fn write_transaction(&self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        rusqlite::Transaction::new_unchecked(&self.db, rusqlite::TransactionBehavior::Immediate)
    }

    pub(crate) fn request_transaction(&self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        // Acquire writer ownership before checking the fully durable retry budget.
        rusqlite::Transaction::new_unchecked(
            &self.progress_db,
            rusqlite::TransactionBehavior::Immediate,
        )
    }

    pub fn open(directory: &Path) -> Result<Self> {
        std::fs::create_dir_all(directory)?;
        let directory = directory.canonicalize()?;
        let maintenance = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("maintenance.lock"))?;
        fs2::FileExt::try_lock_shared(&maintenance).context("update_in_progress")?;
        let migration_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("migration.lock"))?;
        fs2::FileExt::lock_exclusive(&migration_lock)?;
        let db = Connection::open(directory.join("jobs.db"))?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )?;
        let version: u32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("database_version_unsupported");
        }
        let idle_locks = if version > 0 && version < SCHEMA_VERSION {
            let mut locks = Vec::new();
            for name in ["engine.lock", "scheduler.lock"] {
                let lock = std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(directory.join(name))?;
                fs2::FileExt::try_lock_exclusive(&lock)
                    .context("migration_requires_idle_engine")?;
                locks.push(lock);
            }
            locks
        } else {
            Vec::new()
        };
        if version == 0 {
            db.execute_batch(include_str!("../migrations/001_initial.sql"))?;
        }
        if version < 2 {
            if version == 1 {
                // VACUUM INTO includes committed WAL data and leaves the old schema usable.
                let backup = directory.join(format!("jobs-v1-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            db.execute_batch(include_str!("../migrations/002_runtime_queue.sql"))?;
        }
        if version < 3 {
            if version == 2 {
                let backup = directory.join(format!("jobs-v2-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            db.execute_batch(include_str!("../migrations/003_origin_deadlines.sql"))?;
            let mut statement = db.prepare("SELECT id,source FROM jobs")?;
            let sources = statement
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            for (id, source) in sources {
                let url = String::from_utf8(platform::unprotect(&source)?)?;
                db.execute(
                    "INSERT INTO job_origins VALUES (?1,?2)",
                    params![
                        id,
                        platform::checked_url(&url)?.origin().ascii_serialization()
                    ],
                )?;
            }
            db.execute_batch("COMMIT;")?;
        }
        if version < 4 {
            if version == 3 {
                let backup = directory.join(format!("jobs-v3-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            db.execute_batch(include_str!("../migrations/004_workflows.sql"))?;
        }
        if version < 5 {
            if version == 4 {
                let backup = directory.join(format!("jobs-v4-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            db.execute_batch(include_str!("../migrations/005_product_layers.sql"))?;
        }
        if version < 6 {
            if version == 5 {
                let backup = directory.join(format!("jobs-v5-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            db.execute_batch(include_str!("../migrations/006_everyday.sql"))?;
        }
        if version < 7 {
            if version == 6 {
                let backup = directory.join(format!("jobs-v6-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            // Keep additive recovery migration idempotent for restored profiles.
            let has_column: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('policies') WHERE name='recovery_timeout_seconds')",[],|r|r.get(0))?;
            let sql = include_str!("../migrations/007_recovery.sql");
            if has_column {
                db.execute_batch(&sql.replace("ALTER TABLE policies ADD COLUMN recovery_timeout_seconds INTEGER NOT NULL DEFAULT 86400;", ""))?;
            } else {
                db.execute_batch(sql)?;
            }
        }
        if version < 8 {
            if version == 7 {
                let backup = directory.join(format!("jobs-v7-{}.sqlite", Uuid::new_v4()));
                db.execute(
                    "VACUUM INTO ?1",
                    [backup.to_str().context("non_unicode_path")?],
                )?;
            }
            db.execute_batch(include_str!("../migrations/008_request_context.sql"))?;
        }
        // Additive and readable by every schema 8 build.
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS media_components_parent ON media_components(parent_id);
             CREATE INDEX IF NOT EXISTS handoffs_job ON handoffs(job_id);",
        )?;
        drop(idle_locks);
        let progress_db = Connection::open(directory.join("jobs.db"))?;
        progress_db.busy_timeout(std::time::Duration::from_secs(5))?;
        progress_db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        Ok(Self {
            db,
            progress_db,
            directory,
            files: Default::default(),
            _maintenance: maintenance,
        })
    }

    pub(crate) fn lock_file(&self, name: &str) -> Result<std::fs::File> {
        Ok(std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join(name))?)
    }
    pub(crate) fn job_lease_path(&self, id: &str) -> PathBuf {
        self.directory.join(format!("transfer-{id}.lock"))
    }
    /// Exclusive ownership of one job's file and state. Different jobs run side by
    /// side; anything that changes a job, including its transfer, holds its lease.
    pub(crate) fn job_lease(&self, id: &str) -> Result<std::fs::File> {
        let lease = self.lock_file(&format!("transfer-{id}.lock"))?;
        // A reconciling window may look at an abandoned job for a moment, and the
        // queue releases a canceled job's retained file on its next pass.
        for _ in 0..30 {
            if fs2::FileExt::try_lock_exclusive(&lease).is_ok() {
                return Ok(lease);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        bail!("engine_busy")
    }
    pub(crate) fn set_flag(&self, key: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO settings VALUES(?1,'true') ON CONFLICT(key) DO UPDATE SET value='true'",
            [key],
        )?;
        Ok(())
    }

    pub fn add(&self, request: AddJob) -> Result<JobView> {
        self.insert(request, None, false, "Default", None, None)
    }

    pub(crate) fn add_generated(&self, request: AddJob, queue: &str) -> Result<JobView> {
        self.insert(request, None, true, queue, None, None)
    }

    pub fn add_handoff(&self, request: AddJob, request_id: &str) -> Result<JobView> {
        if Uuid::parse_str(request_id).is_err() {
            bail!("invalid_request_id");
        }
        self.insert(request, Some(request_id), false, "Default", None, None)
    }

    pub fn handoff_job(&self, request_id: &str) -> Result<Option<JobView>> {
        use rusqlite::OptionalExtension;
        let id: Option<String> = self
            .db
            .query_row(
                "SELECT job_id FROM handoffs WHERE request_id=?1",
                [request_id],
                |r| r.get(0),
            )
            .optional()?;
        id.map(|id| self.view(&id)).transpose()
    }

    pub(crate) fn insert(
        &self,
        request: AddJob,
        handoff: Option<&str>,
        unique: bool,
        queue: &str,
        capture: Option<(&str, u64, i64)>,
        initial: Option<&str>,
    ) -> Result<JobView> {
        let queue = crate::workflows::checked_queue_name(queue)?;
        let url = platform::checked_url(&request.url)?;
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if let Some(request_id) = handoff {
            use rusqlite::OptionalExtension;
            let existing = transaction
                .query_row(
                    "SELECT job_id FROM handoffs WHERE request_id=?1",
                    [request_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if let Some(id) = existing {
                let job = self.get(&id)?;
                if job.url != url.as_str() {
                    bail!("handoff_id_conflict");
                }
                drop(transaction);
                return self.view(&id);
            }
        }
        let destination = if unique {
            let name = request
                .destination
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid_filename")?;
            let directory = request
                .destination
                .parent()
                .context("invalid_destination")?;
            let (stem, extension) = name
                .rsplit_once('.')
                .map_or((name, String::new()), |(stem, extension)| {
                    (stem, format!(".{extension}"))
                });
            let mut available = None;
            for number in 1..=10_000 {
                let candidate = directory.join(if number == 1 {
                    name.to_owned()
                } else {
                    format!("{stem} ({number}){extension}")
                });
                if candidate.symlink_metadata().is_ok() {
                    continue;
                }
                let candidate = platform::destination(&candidate)?;
                let used: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM jobs WHERE destination=?1 COLLATE NOCASE)",
                    [candidate.to_str().context("non_unicode_path")?],
                    |r| r.get(0),
                )?;
                if !used {
                    available = Some(candidate);
                    break;
                }
            }
            available.context("no_available_filename")?
        } else {
            let destination = platform::destination(&request.destination)?;
            let used: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM jobs WHERE destination=?1 COLLATE NOCASE)",
                [destination.to_str().context("non_unicode_path")?],
                |r| r.get(0),
            )?;
            if used {
                bail!("destination_in_use");
            }
            destination
        };
        if let Some(digest) = &request.expected_sha256
            && (digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            bail!("invalid_sha256");
        }
        let id = Uuid::new_v4().to_string();
        let staging = destination
            .parent()
            .context("invalid_destination")?
            .join(format!(".idmxl-{id}.part"));
        transaction.execute("INSERT INTO jobs(id,source,display_url,destination,staging,replayable,expected_sha256,created) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id, platform::protect(url.as_str().as_bytes())?, platform::display_url(&url), destination.to_str().context("non_unicode_path")?, staging.to_str().context("non_unicode_path")?, request.replayable, request.expected_sha256.map(|s|s.to_ascii_lowercase()), now()])?;
        transaction.execute(
            "INSERT INTO policies(job_id,queue_name) VALUES (?1,?2)",
            params![id, queue],
        )?;
        if request.replayable {
            // A ceiling, not a target: transfers open four connections and keep more
            // only while that measurably helps.
            transaction.execute("UPDATE policies SET connections=8 WHERE job_id=?1", [&id])?;
            transaction.execute(
                "INSERT INTO settings VALUES(?1,'true')",
                [format!("adaptive:{id}")],
            )?;
        }
        transaction.execute(
            "INSERT INTO job_origins VALUES (?1,?2)",
            params![id, url.origin().ascii_serialization()],
        )?;
        if let Some(request_id) = handoff {
            transaction.execute(
                "INSERT INTO handoffs(request_id,job_id) VALUES (?1,?2)",
                params![request_id, id],
            )?;
            transaction.execute("UPDATE jobs SET public_only=1 WHERE id=?1", [&id])?;
            if let Some((etag, total, expires)) = capture {
                transaction.execute(
                    "INSERT INTO capture_handoffs VALUES(?1,'ready',?2,?3,?4)",
                    params![request_id, expires, etag, total],
                )?;
                transaction.execute(
                    "UPDATE jobs SET state='awaiting_browser',requested='paused' WHERE id=?1",
                    [&id],
                )?;
            }
        }
        if let Some(state) = initial {
            transaction.execute(
                "UPDATE jobs SET state=?2,requested='paused' WHERE id=?1",
                params![id, state],
            )?;
        }
        transaction.commit()?;
        self.view(&id)
    }

    pub fn get(&self, id: &str) -> Result<Job> {
        let data = self.db.query_row("SELECT id,source,display_url,destination,staging,replayable,state,generation,total,etag,resolved_url,mode,durable,expected_sha256,actual_sha256,error,requested,publication_file_id FROM jobs WHERE id=?1", [id], |r| {
            Ok((r.get::<_,String>(0)?,r.get::<_,Vec<u8>>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,bool>(5)?,r.get::<_,String>(6)?,r.get::<_,u64>(7)?,r.get::<_,Option<u64>>(8)?,r.get::<_,Option<String>>(9)?,r.get::<_,Option<Vec<u8>>>(10)?,r.get::<_,String>(11)?,r.get::<_,u64>(12)?,r.get::<_,Option<String>>(13)?,r.get::<_,Option<String>>(14)?,r.get::<_,Option<String>>(15)?,r.get::<_,String>(16)?,r.get::<_,Option<String>>(17)?))
        }).context("job_not_found")?;
        let runtime = self.db.query_row(
            "SELECT received,speed,eta,public_only FROM jobs WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let source = String::from_utf8(platform::unprotect(&data.1)?)?;
        let retry_not_before = if self.setting_bool(&format!("retry_override:{id}"), false)? {
            None
        } else {
            let origin = self.retry_deadline(&source)?;
            let recovery = self.recovery_info(id)?.map(|r| r.0).filter(|n| *n > now());
            origin.into_iter().chain(recovery).max()
        };
        Ok(Job {
            id: data.0,
            url: source,
            display_url: data.2,
            destination: data.3.into(),
            staging: data.4.into(),
            replayable: data.5,
            state: data.6,
            generation: data.7,
            total: data.8,
            etag: data.9,
            resolved_url: data
                .10
                .map(|s| platform::unprotect(&s).and_then(|bytes| Ok(String::from_utf8(bytes)?)))
                .transpose()?,
            mode: data.11,
            durable: data.12,
            expected_sha256: data.13,
            actual_sha256: data.14,
            error: data.15,
            requested: data.16,
            publication_file_id: data.17,
            received: runtime.0,
            speed: runtime.1,
            eta: runtime.2,
            public_only: runtime.3,
            policy: self.policy(id)?,
            retry_not_before,
        })
    }

    pub fn view(&self, id: &str) -> Result<JobView> {
        let mut view: JobView = self.get(id)?.into();
        view.created_ms = self
            .db
            .query_row("SELECT created FROM jobs WHERE id=?1", [id], |r| r.get(0))?;
        if self.setting_bool(&format!("file_deleted:{id}"), false)? {
            view.file_available = false;
        }
        view.queue_window_open = self.queue_open(&view.policy.queue_name)?;
        (view.transfer_requests, view.failed_requests) = self.request_counts(id)?;
        if let Some((_, attempt, status)) = self.recovery_info(id)? {
            view.last_http_status = Some(status);
            view.recovery_attempts = attempt;
        }
        Ok(view)
    }
    pub fn list(&self) -> Result<Vec<JobView>> {
        self.views(false)
    }

    /// The same views as `view`, for the newest 1,000 jobs in one query. Windows
    /// polls this while it is open, so it never decrypts a source address and
    /// checks each finished file only every few seconds.
    pub(crate) fn views(&self, committed_only: bool) -> Result<Vec<JobView>> {
        let mut statement = self.db.prepare_cached(
            r#"
            SELECT j.id,j.created,j.display_url,j.destination,j.state,j.generation,j.total,j.durable,
                   j.received,j.speed,j.eta,j.mode,j.replayable,j.actual_sha256,j.error,
                   p.queue_name,p.priority,p.not_before,p.deadline,p.connections,p.retries,
                   p.speed_limit,p.recovery_timeout_seconds,
                   EXISTS(SELECT 1 FROM settings WHERE key='adaptive:'||j.id AND value='true'),
                   EXISTS(SELECT 1 FROM settings WHERE key='file_deleted:'||j.id AND value='true'),
                   EXISTS(SELECT 1 FROM settings WHERE key='retry_override:'||j.id AND value='true'),
                   c.until_ms,r.next_ms,r.http_status,r.attempts,
                   COALESCE(own.started,0)+COALESCE(parts.started,0),
                   COALESCE(own.failed,0)+COALESCE(parts.failed,0)
            FROM jobs j
            JOIN policies p ON p.job_id=j.id
            LEFT JOIN job_origins o ON o.job_id=j.id
            LEFT JOIN origin_cooldowns c ON c.origin=o.origin AND c.until_ms>?1
            LEFT JOIN recovery_jobs r ON r.job_id=j.id
            LEFT JOIN (SELECT job_id,SUM(started) started,SUM(total_failures) failed
                       FROM request_attempts GROUP BY job_id) own ON own.job_id=j.id
            LEFT JOIN (SELECT m.parent_id,SUM(a.started) started,SUM(a.total_failures) failed
                       FROM media_components m JOIN request_attempts a ON a.job_id=m.job_id
                       GROUP BY m.parent_id) parts ON parts.parent_id=j.id
            WHERE j.state!='media_component' AND j.id NOT IN (SELECT job_id FROM media_components)
              AND (NOT ?2 OR j.id NOT IN (SELECT h.job_id FROM capture_handoffs k
                   JOIN handoffs h USING(request_id) WHERE k.phase!='committed'))
            ORDER BY j.created DESC,j.rowid DESC LIMIT 1000
        "#,
        )?;
        let at = now();
        let text = |n: u64| n.to_string();
        let mut windows = std::collections::HashMap::<String, bool>::new();
        let mut files = self.files.borrow_mut();
        let mut rows = statement.query(params![at, committed_only])?;
        let mut views = Vec::new();
        while let Some(r) = rows.next()? {
            let state: String = r.get(4)?;
            let destination: String = r.get(3)?;
            let queue: String = r.get(15)?;
            let queue_window_open = match windows.get(&queue) {
                Some(open) => *open,
                None => {
                    let open = self.queue_open(&queue)?;
                    windows.insert(queue.clone(), open);
                    open
                }
            };
            let retry = if r.get(25)? {
                None
            } else {
                let recovery = r.get::<_, Option<i64>>(27)?.filter(|n| *n > at);
                r.get::<_, Option<i64>>(26)?
                    .into_iter()
                    .chain(recovery)
                    .max()
            };
            let deleted: bool = r.get(24)?;
            views.push(JobView {
                id: r.get(0)?,
                created_ms: r.get(1)?,
                source: r.get(2)?,
                name: Path::new(&destination)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                file_available: state == "completed" && !deleted && files.exists(&destination),
                destination,
                state,
                generation: r.get(5)?,
                total_bytes: r.get::<_, Option<u64>>(6)?.map(text),
                durable_bytes: text(r.get(7)?),
                received_bytes: text(r.get::<_, u64>(8)?.max(r.get(7)?)),
                speed_bytes_per_second: text(r.get(9)?),
                eta_seconds: r.get::<_, Option<u64>>(10)?.map(text),
                mode: r.get(11)?,
                replayable: r.get(12)?,
                sha256: r.get(13)?,
                error: r.get(14)?,
                policy: JobPolicy {
                    queue_name: queue,
                    priority: r.get(16)?,
                    not_before: r.get(17)?,
                    deadline: r.get(18)?,
                    connections: r.get(19)?,
                    retries: r.get(20)?,
                    speed_limit: r.get(21)?,
                    recovery_timeout_seconds: r.get(22)?,
                    adaptive: r.get(23)?,
                },
                retry_not_before: retry.map(|n| n.to_string()),
                queue_window_open,
                last_http_status: r.get(28)?,
                recovery_attempts: r.get::<_, Option<u32>>(29)?.unwrap_or(0),
                transfer_requests: text(r.get(30)?),
                failed_requests: text(r.get(31)?),
            });
        }
        Ok(views)
    }

    /// Changes whenever another connection commits, without reading any table.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.db.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }
    pub fn request(&self, id: &str, action: &str) -> Result<JobView> {
        self.capture_runnable(id)?;
        if !matches!(action, "paused" | "canceled" | "queued") {
            bail!("invalid_control_action");
        }
        let job = self.get(id)?;
        if action == "queued" && job.state == "failed" {
            self.reset_retry_budget(id)?;
        }
        if job.state == "preparing_media" && action != "canceled" {
            bail!("media_preparation_incomplete");
        }
        if matches!(job.state.as_str(), "completed" | "publishing" | "canceled")
            || action == "queued"
                && matches!(job.state.as_str(), "downloading" | "pausing" | "verifying")
        {
            bail!("job_not_interruptible");
        }
        self.db.execute("UPDATE jobs SET requested=?1,state=CASE WHEN state IN ('downloading','verifying') THEN 'pausing' ELSE ?1 END WHERE id=?2",params![action,id])?;
        self.view(id)
    }
    pub(crate) fn state(&self, id: &str, state: &str, error: Option<&str>) -> Result<()> {
        self.db.execute(
            "UPDATE jobs SET state=?1,error=?2,speed=0,eta=NULL WHERE id=?3",
            params![state, error, id],
        )?;
        Ok(())
    }
    pub(crate) fn begin(&self, id: &str, state: &str, requested: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE jobs SET state='downloading',requested='run',error=NULL,received=durable,speed=0,eta=NULL,last_started=?2 WHERE id=?1 AND state=?3 AND requested=?4",
            params![id,now(),state,requested],
        )? > 0)
    }
    pub(crate) fn requested(&self, id: &str) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT requested FROM jobs WHERE id=?1", [id], |r| r.get(0))?)
    }
    pub(crate) fn identity(
        &self,
        id: &str,
        total: Option<u64>,
        etag: Option<&str>,
        resolved: &str,
        mode: &str,
        reset: bool,
    ) -> Result<()> {
        let transaction = self.write_transaction()?;
        if reset {
            transaction.execute("DELETE FROM extents WHERE job_id=?1", [id])?;
            transaction.execute(
                "UPDATE jobs SET generation=generation+1,durable=0,received=0,actual_sha256=NULL WHERE id=?1",
                [id],
            )?;
        }
        transaction.execute(
            "UPDATE jobs SET total=?1,etag=?2,resolved_url=?3,mode=?4 WHERE id=?5",
            params![
                total,
                etag,
                platform::protect(resolved.as_bytes())?,
                mode,
                id
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }
    pub(crate) fn extents(&self, id: &str, generation: u64) -> Result<Vec<Extent>> {
        let mut statement=self.db.prepare("SELECT offset,length,digest FROM extents WHERE job_id=?1 AND generation=?2 ORDER BY offset")?;
        Ok(statement
            .query_map(params![id, generation], |r| {
                Ok(Extent {
                    offset: r.get(0)?,
                    length: r.get(1)?,
                    digest: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub(crate) fn forget_extent(&self, id: &str, offset: u64) -> Result<()> {
        let transaction = self.write_transaction()?;
        transaction.execute(
            "DELETE FROM extents WHERE job_id=?1 AND offset=?2",
            params![id, offset],
        )?;
        transaction.execute("UPDATE jobs SET durable=COALESCE((SELECT SUM(length) FROM extents WHERE job_id=?1),0) WHERE id=?1",[id])?;
        transaction.commit()?;
        Ok(())
    }
    pub(crate) fn checkpoint(&self, id: &str, generation: u64, extent: &Extent) -> Result<()> {
        self.checkpoint_many(id, generation, std::slice::from_ref(extent))
    }

    /// The caller flushes every supplied extent before entering this transaction.
    /// Replacements contribute only their delta, so replaying a batch is idempotent.
    pub(crate) fn checkpoint_many(
        &self,
        id: &str,
        generation: u64,
        extents: &[Extent],
    ) -> Result<()> {
        let transaction = self.write_transaction()?;
        let current: u64 =
            transaction.query_row("SELECT generation FROM jobs WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        if current != generation {
            bail!("stale_extent_generation");
        }
        let mut delta = 0i64;
        {
            let mut previous = transaction.prepare_cached(
                "SELECT length FROM extents WHERE job_id=?1 AND offset=?2 AND generation=?3",
            )?;
            let mut insert = transaction.prepare_cached("INSERT OR REPLACE INTO extents(job_id,generation,offset,length,digest) VALUES(?1,?2,?3,?4,?5)")?;
            for extent in extents {
                use rusqlite::OptionalExtension;
                let old: i64 = previous
                    .query_row(params![id, extent.offset, generation], |r| r.get(0))
                    .optional()?
                    .unwrap_or(0);
                let length = i64::try_from(extent.length)?;
                delta = delta
                    .checked_add(length - old)
                    .context("extent_size_overflow")?;
                insert.execute(params![
                    id,
                    generation,
                    extent.offset,
                    length,
                    extent.digest
                ])?;
            }
        }
        transaction.execute(
            "UPDATE jobs SET durable=durable+?1 WHERE id=?2",
            params![delta, id],
        )?;
        crate::fault::point("before_extent_commit");
        transaction.commit()?;
        crate::fault::point("after_extent_commit");
        Ok(())
    }
    pub(crate) fn publication_intent(
        &self,
        id: &str,
        total: u64,
        digest: &str,
        file_id: &str,
    ) -> Result<()> {
        self.db.execute("UPDATE jobs SET state='publishing',total=?1,actual_sha256=?2,publication_file_id=?3 WHERE id=?4",params![total,digest,file_id,id])?;
        Ok(())
    }
    pub(crate) fn complete(&self, id: &str) -> Result<()> {
        let transaction = self.write_transaction()?;
        transaction.execute("UPDATE jobs SET state='completed',durable=total,received=total,speed=0,eta=NULL,requested='run',error=NULL WHERE id=?1",[id])?;
        transaction.execute("INSERT OR IGNORE INTO completion_events(job_id,created) SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM media_components WHERE job_id=?1)",params![id,now()])?;
        transaction.commit()?;
        Ok(())
    }
    /// Return jobs whose transfer process is gone to a state the user can resume.
    pub fn recover_active(&self) -> Result<()> {
        const ACTIVE: &str = "state IN ('downloading','pausing','verifying')";
        let mut query = self
            .db
            .prepare_cached(&format!("SELECT id FROM jobs WHERE {ACTIVE}"))?;
        let ids = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            // A running transfer holds its lease before it enters these states.
            let lease = self.lock_file(&format!("transfer-{id}.lock"))?;
            if fs2::FileExt::try_lock_exclusive(&lease).is_ok() {
                self.db.execute(&format!("UPDATE jobs SET state=CASE WHEN requested='canceled' THEN 'canceled' ELSE 'paused' END,error='interrupted',received=durable,speed=0,eta=NULL WHERE id=?1 AND {ACTIVE}"),[&id])?;
            }
        }
        Ok(())
    }

    pub(crate) fn progress(
        &self,
        id: &str,
        received: u64,
        speed: u64,
        total: Option<u64>,
    ) -> Result<()> {
        let eta = total
            .filter(|_| speed > 0)
            .map(|n| n.saturating_sub(received).div_ceil(speed));
        self.progress_db.execute(
            "UPDATE jobs SET received=MAX(durable,?1),speed=?2,eta=?3,total=COALESCE(total,?4) WHERE id=?5",
            params![received, speed, eta, total, id],
        )?;
        Ok(())
    }

    /// A volatile display update that need not reach the disk before the next one.
    pub(crate) fn progress_execute(&self, sql: &str, values: impl rusqlite::Params) -> Result<()> {
        self.progress_db.prepare_cached(sql)?.execute(values)?;
        Ok(())
    }

    pub fn policy(&self, id: &str) -> Result<JobPolicy> {
        let mut policy = self.db.query_row("SELECT queue_name,priority,not_before,deadline,connections,retries,speed_limit FROM policies WHERE job_id=?1", [id], |r| Ok(JobPolicy {
            queue_name:r.get(0)?,priority:r.get(1)?,not_before:r.get(2)?,deadline:r.get(3)?,connections:r.get(4)?,retries:r.get(5)?,speed_limit:r.get(6)?,adaptive:false,recovery_timeout_seconds:86400
        }))?;
        policy.adaptive = self.setting_bool(&format!("adaptive:{id}"), false)?;
        policy.recovery_timeout_seconds = self.db.query_row(
            "SELECT recovery_timeout_seconds FROM policies WHERE job_id=?1",
            [id],
            |r| r.get(0),
        )?;
        Ok(policy)
    }

    pub fn set_policy(&self, id: &str, policy: &JobPolicy) -> Result<JobView> {
        if policy.queue_name.trim().is_empty()
            || policy.queue_name.len() > 64
            || policy.queue_name.chars().any(char::is_control)
            || !(-1000..=1000).contains(&policy.priority)
            || !(1..=8).contains(&policy.connections)
            || policy.retries > 5
            || !(1..=604800).contains(&policy.recovery_timeout_seconds)
            || policy.not_before < 0
            || policy.deadline.is_some_and(|n| n <= policy.not_before)
            || policy.speed_limit > i64::MAX as u64
        {
            bail!("invalid_queue_policy");
        }
        self.get(id)?;
        let transaction = self.write_transaction()?;
        transaction.execute("UPDATE policies SET queue_name=?1,priority=?2,not_before=?3,deadline=?4,connections=?5,retries=?6,speed_limit=?7 WHERE job_id=?8",
            params![policy.queue_name.trim(),policy.priority,policy.not_before,policy.deadline,policy.connections,policy.retries,policy.speed_limit,id])?;
        transaction.execute("INSERT INTO settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![format!("adaptive:{id}"),policy.adaptive.to_string()])?;
        transaction.execute(
            "UPDATE policies SET recovery_timeout_seconds=?2 WHERE job_id=?1",
            params![id, policy.recovery_timeout_seconds],
        )?;
        transaction.commit()?;
        self.view(id)
    }

    pub fn set_queue_running(&self, running: bool) -> Result<()> {
        self.db.execute(
            "UPDATE settings SET value=?1 WHERE key='queue_running'",
            [running.to_string()],
        )?;
        Ok(())
    }
    pub fn queue_running(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT value FROM settings WHERE key='queue_running'",
            [],
            |r| r.get::<_, String>(0),
        )? == "true")
    }
    pub fn global_speed_limit(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row(
                "SELECT value FROM settings WHERE key='global_speed_limit'",
                [],
                |r| r.get::<_, String>(0),
            )?
            .parse()?)
    }
    pub fn set_global_speed_limit(&self, limit: u64) -> Result<()> {
        if limit > i64::MAX as u64 {
            bail!("invalid_speed_limit");
        }
        self.db.execute(
            "UPDATE settings SET value=?1 WHERE key='global_speed_limit'",
            [limit.to_string()],
        )?;
        Ok(())
    }
    /// A cheap check for the scheduler's watcher; it never decrypts the job.
    pub(crate) fn has_new_checkpoint(&self, id: &str, baseline: u64) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT mode='ranged' AND durable>?2 FROM jobs WHERE id=?1")?
            .query_row(params![id, baseline], |r| r.get(0))?)
    }
    /// Block hashes only matter for resuming. A day after a file is finished they
    /// are thousands of dead rows per large download.
    pub(crate) fn forget_old_recovery_data(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM extents WHERE job_id IN (SELECT id FROM jobs WHERE state='completed' AND last_started<?1)",
            [now() - 86_400_000],
        )?;
        Ok(())
    }
    /// How many downloads the queue may run together.
    pub fn active_downloads(&self) -> Result<usize> {
        use rusqlite::OptionalExtension;
        let saved: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM settings WHERE key='active_downloads'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(saved
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_ACTIVE_DOWNLOADS)
            .clamp(1, MAX_ACTIVE_DOWNLOADS))
    }
    pub fn set_active_downloads(&self, count: usize) -> Result<()> {
        if !(1..=MAX_ACTIVE_DOWNLOADS).contains(&count) {
            bail!("invalid_active_downloads");
        }
        self.db.execute("INSERT INTO settings VALUES('active_downloads',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[count.to_string()])?;
        Ok(())
    }
    /// The first eligible job the caller accepts, in queue order.
    pub(crate) fn next_queued(
        &self,
        accept: impl Fn(&Candidate) -> bool,
    ) -> Result<Option<Candidate>> {
        let mut statement = self.db.prepare_cached(
            r#"
            SELECT j.id,p.queue_name,j.state,p.priority,o.origin,COALESCE(s.interval_ms,0)
            FROM jobs j
            JOIN policies p ON p.job_id=j.id JOIN job_origins o ON o.job_id=j.id
            LEFT JOIN origin_cooldowns c ON c.origin=o.origin
            LEFT JOIN origin_pacing s ON s.origin=o.origin
            LEFT JOIN recovery_jobs r ON r.job_id=j.id
            WHERE j.state IN ('queued','waiting','publishing')
              AND j.id NOT IN (SELECT job_id FROM media_components)
              AND j.requested NOT IN ('paused','canceled')
              AND p.not_before<=?1 AND (p.deadline IS NULL OR p.deadline>?1)
              AND (c.until_ms IS NULL OR c.until_ms<=?1)
              AND (r.next_ms IS NULL OR r.next_ms<=?1 OR j.state!='waiting')
            ORDER BY (SELECT MAX(j2.last_started) FROM jobs j2
                      JOIN policies p2 ON p2.job_id=j2.id WHERE p2.queue_name=p.queue_name),
                     p.priority DESC,j.last_started,j.created,j.rowid
        "#,
        )?;
        let candidates = statement.query_map([now()], |r| {
            Ok((
                r.get::<_, String>(2)?,
                Candidate {
                    id: r.get(0)?,
                    queue: r.get(1)?,
                    priority: r.get(3)?,
                    origin: r.get(4)?,
                    slowed: r.get::<_, i64>(5)? >= 1000,
                },
            ))
        })?;
        for candidate in candidates {
            let (state, candidate) = candidate?;
            // Publication recovery does not fetch a new body and must not wait for a window.
            if accept(&candidate) && (state == "publishing" || self.queue_open(&candidate.queue)?) {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    pub fn retry_deadline(&self, url: &str) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .db
            .query_row(
                "SELECT until_ms FROM origin_cooldowns WHERE origin=?1 AND until_ms>?2",
                params![
                    platform::checked_url(url)?.origin().ascii_serialization(),
                    now()
                ],
                |r| r.get(0),
            )
            .optional()?)
    }
    pub(crate) fn defer_origin(&self, url: &str, delay: std::time::Duration) -> Result<()> {
        let deadline = now().saturating_add(delay.as_millis().min(i64::MAX as u128) as i64);
        self.db.execute("INSERT INTO origin_cooldowns VALUES (?1,?2) ON CONFLICT(origin) DO UPDATE SET until_ms=MAX(until_ms,excluded.until_ms)",params![platform::checked_url(url)?.origin().ascii_serialization(),deadline])?;
        Ok(())
    }
    pub(crate) fn progress_execute_pacing(&self, origin: &str) -> Result<()> {
        // Keep recent throttling memory through short successful bursts. Relax
        // by only 1/8 after 64 successes and at least two rejection-free minutes.
        self.progress_db.execute("UPDATE origin_pacing SET interval_ms=CASE WHEN successes>=63 AND COALESCE((SELECT until_ms FROM origin_cooldowns WHERE origin=?1),0)+120000<=?2 THEN MAX(50,interval_ms-interval_ms/8) ELSE interval_ms END,successes=CASE WHEN successes>=63 AND COALESCE((SELECT until_ms FROM origin_cooldowns WHERE origin=?1),0)+120000<=?2 THEN 0 ELSE MIN(64,successes+1) END WHERE origin=?1",params![origin,now()])?;
        Ok(())
    }
}

/// One job the scheduler could start now.
pub(crate) struct Candidate {
    pub id: String,
    pub queue: String,
    pub priority: i32,
    pub origin: String,
    /// The origin has rejected requests recently enough to still be paced.
    pub slowed: bool,
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_checkpoints_are_idempotent_and_stale_generations_roll_back() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let job = store
            .add(AddJob {
                url: "https://example.org/file".into(),
                destination: root.path().join("file.bin"),
                replayable: true,
                expected_sha256: None,
            })
            .unwrap();
        let extents: Vec<_> = (0..64)
            .map(|i| Extent {
                offset: i * 1024,
                length: 1024,
                digest: format!("hash-{i}"),
            })
            .collect();
        store.checkpoint_many(&job.id, 0, &extents).unwrap();
        store.checkpoint_many(&job.id, 0, &extents).unwrap();
        assert_eq!(store.get(&job.id).unwrap().durable, 64 * 1024);
        let replacement = Extent {
            offset: 0,
            length: 512,
            digest: "replacement".into(),
        };
        store.checkpoint(&job.id, 0, &replacement).unwrap();
        assert_eq!(store.get(&job.id).unwrap().durable, 64 * 1024 - 512);
        assert!(store.checkpoint_many(&job.id, 1, &extents).is_err());
        assert_eq!(store.get(&job.id).unwrap().durable, 64 * 1024 - 512);
        assert_eq!(store.extents(&job.id, 0).unwrap()[0].length, 512);
        // Transient progress never changes the critical connection's durability.
        store.progress(&job.id, 100000, 1, Some(200000)).unwrap();
        assert_eq!(
            store
                .db
                .query_row("PRAGMA synchronous", [], |r| r.get::<_, u8>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .progress_db
                .query_row("PRAGMA synchronous", [], |r| r.get::<_, u8>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn the_polled_list_matches_every_individual_view() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("state")).unwrap();
        let mut ids = Vec::new();
        for index in 0..6 {
            let destination = root.path().join(format!("file {index}.bin"));
            let job = store
                .add(crate::AddJob {
                    url: format!("https://host{}.example/{index}?token=secret", index % 2),
                    destination,
                    replayable: index % 2 == 0,
                    expected_sha256: None,
                })
                .unwrap();
            store.start_request(&job.id, 0, 0, -1, 9).unwrap();
            ids.push(job.id);
        }
        // Finished with its file, finished without it, and deleted by the user.
        for id in &ids[..3] {
            store.db.execute("UPDATE jobs SET state='completed',total=5,durable=5,actual_sha256='aa' WHERE id=?1",[id]).unwrap();
        }
        std::fs::write(root.path().join("file 0.bin"), b"12345").unwrap();
        std::fs::write(root.path().join("file 2.bin"), b"12345").unwrap();
        store.set_flag(&format!("file_deleted:{}", ids[2])).unwrap();
        // A shared cooldown, a personal wait, and an override that hides both.
        let rejected = crate::transport::Throttled {
            url: "https://host1.example/x".into(),
            delay: None,
            status: 429,
            invalid_retry_after: false,
            paced: false,
        };
        store
            .schedule_recovery(&ids[3], &rejected, std::time::Duration::from_secs(60))
            .unwrap();
        store
            .set_flag(&format!("retry_override:{}", ids[5]))
            .unwrap();
        store
            .set_queue_window(
                "Default",
                Some(&crate::QueueWindow {
                    days: 127,
                    start_minute: 0,
                    end_minute: 0,
                }),
            )
            .unwrap();
        // Parts are hidden, but their requests count towards the video.
        let folder = root.path().join("parts");
        std::fs::create_dir(&folder).unwrap();
        let source = ("https://host0.example/part".to_owned(), None);
        let parts = store
            .insert_components(&ids[4], &folder, &[source], true, true)
            .unwrap();
        store.start_request(&parts[0], 0, 0, -1, 9).unwrap();

        let list = store.list().unwrap();
        assert_eq!(list.len(), ids.len());
        assert!(list[0].created_ms >= list[5].created_ms);
        for view in &list {
            assert_eq!(
                serde_json::to_value(view).unwrap(),
                serde_json::to_value(store.view(&view.id).unwrap()).unwrap()
            );
        }
        let available = |id: &str| list.iter().find(|v| v.id == id).unwrap().file_available;
        assert_eq!(
            [&ids[0], &ids[1], &ids[2]].map(|id| available(id)),
            [true, false, false]
        );
    }
    #[test]
    fn regrouping_failed_ranges_does_not_reset_retry_budgets() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let job = store
            .add(AddJob {
                url: "https://example.org/file".into(),
                destination: root.path().join("file.bin"),
                replayable: true,
                expected_sha256: None,
            })
            .unwrap();
        let block = crate::transport::RECOVERY_BLOCK;
        store.start_range(&job.id, 0, 0, 3 * block, 0).unwrap();
        assert_eq!(store.failed_range(&job.id, 0, 0, 3 * block).unwrap(), 1);
        assert!(store.start_range(&job.id, 0, block, block, 0).is_err());
        assert_eq!(
            store.request_counts(&job.id).unwrap(),
            ("1".into(), "1".into())
        );
        store.reset_retry_budget(&job.id).unwrap();
        store.start_range(&job.id, 0, block, block, 0).unwrap();
        assert_eq!(
            store.request_counts(&job.id).unwrap(),
            ("2".into(), "1".into())
        );
    }
    #[test]
    fn v3_upgrade_waits_for_scheduler_and_preserves_jobs_in_backup() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let job = store
            .add(AddJob {
                url: "https://example.org/file?token=protected".into(),
                destination: root.path().join("result.bin"),
                replayable: true,
                expected_sha256: None,
            })
            .unwrap();
        store.db.execute_batch("DROP TABLE request_attempts; DROP TABLE completion_events; DROP TABLE media_components; DROP TABLE media_jobs; DROP TABLE capture_handoffs; DROP TABLE queue_windows; DROP INDEX jobs_destination_lookup; PRAGMA user_version=3;").unwrap();
        drop(store);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.path().join("scheduler.lock"))
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        assert_eq!(
            Store::open(root.path()).err().unwrap().to_string(),
            "migration_requires_idle_engine"
        );
        drop(lock);
        let upgraded = Store::open(root.path()).unwrap();
        assert_eq!(
            upgraded.view(&job.id).unwrap().source,
            "https://example.org/file"
        );
        assert_eq!(
            upgraded
                .db
                .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        let path = std::fs::read_dir(root.path())
            .unwrap()
            .filter_map(|p| p.ok())
            .find(|p| p.file_name().to_string_lossy().starts_with("jobs-v3-"))
            .unwrap()
            .path();
        let old = Connection::open(path).unwrap();
        assert_eq!(
            old.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            3
        );
        assert_eq!(
            old.query_row("SELECT id FROM jobs", [], |r| r.get::<_, String>(0))
                .unwrap(),
            job.id
        );
        assert_eq!(
            old.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    #[test]
    fn migration_waits_for_idle_engine_and_backs_up_old_schema() {
        let root = tempfile::tempdir().unwrap();
        let db = Connection::open(root.path().join("jobs.db")).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_runtime_queue.sql"))
            .unwrap();
        drop(db);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.path().join("engine.lock"))
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        let error = Store::open(root.path())
            .err()
            .expect("migration must not run beside an old writer");
        assert_eq!(error.to_string(), "migration_requires_idle_engine");
        drop(lock);
        let store = Store::open(root.path()).unwrap();
        assert_eq!(
            store
                .db
                .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        let backup = std::fs::read_dir(root.path())
            .unwrap()
            .filter_map(|n| n.ok())
            .find(|n| n.file_name().to_string_lossy().starts_with("jobs-v2-"))
            .unwrap();
        let old = Connection::open(backup.path()).unwrap();
        assert_eq!(
            old.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            old.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }
}
