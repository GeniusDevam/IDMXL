//! One coordinator per profile starts eligible jobs on a few persistent workers.
use crate::{Engine, RunOptions, Store, engine::Sessions, store::Candidate};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// What is running now. Only the coordinator adds jobs, so starts stay in queue order.
#[derive(Default)]
struct Board {
    running: Mutex<HashMap<String, String>>,
    /// Every slot is taken, so a job in another queue can only run if one yields.
    full: AtomicBool,
}
impl Board {
    fn running(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// A server that recently rejected requests gets one download at a time.
    fn accepts(&self, job: &Candidate) -> bool {
        let running = self.running();
        !running.contains_key(&job.id)
            && !(job.slowed && running.values().any(|origin| *origin == job.origin))
    }
}

struct Worker {
    jobs: Sender<String>,
    thread: JoinHandle<()>,
}

/// Failed and paused jobs require an explicit retry; one-use URLs are never replayed here.
pub fn drain(engine: &Engine, watch: bool, stop: Arc<AtomicBool>) -> Result<()> {
    drain_notifying(engine, watch, stop, || Ok(()))
}

/// A launcher receives readiness only after this worker owns the scheduler lock.
pub fn drain_notifying(
    engine: &Engine,
    watch: bool,
    stop: Arc<AtomicBool>,
    ready: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let lock = engine.store.lock_file("scheduler.lock")?;
    // An open window tests this lock for a moment to see whether a queue is running.
    let mut attempts = 0;
    while let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
        attempts += 1;
        if attempts > 10 {
            return Err(error).context("scheduler_busy");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    engine.reconcile()?;
    engine.store.forget_old_recovery_data()?;
    ready()?;
    let board = Arc::new(Board::default());
    let (report, finished) = channel::<(usize, Result<()>)>();
    let mut workers: Vec<Worker> = Vec::new();
    let mut idle: Vec<usize> = Vec::new();
    let outcome = coordinate(
        engine,
        watch,
        &stop,
        &board,
        &finished,
        &mut idle,
        &mut workers,
        &report,
    );
    // Active jobs watch the same stop and queue controls, so they end by themselves
    // unless this coordinator is leaving because of an error.
    if outcome.is_err() {
        stop.store(true, Ordering::Relaxed);
    }
    for worker in workers {
        drop(worker.jobs);
        let _ = worker.thread.join();
    }
    engine.release_sessions();
    outcome
}

#[allow(clippy::too_many_arguments)]
fn coordinate(
    engine: &Engine,
    watch: bool,
    stop: &Arc<AtomicBool>,
    board: &Arc<Board>,
    finished: &Receiver<(usize, Result<()>)>,
    idle: &mut Vec<usize>,
    workers: &mut Vec<Worker>,
    report: &Sender<(usize, Result<()>)>,
) -> Result<()> {
    let store = &engine.store;
    while !stop.load(Ordering::Relaxed) && store.queue_running()? {
        store.expire_recoveries()?;
        engine.prune_sessions();
        // Splitting one ceiling between changing transfers would waste part of it,
        // so a global speed limit runs one download that can use all of it.
        let slots = if store.global_speed_limit()? > 0 {
            1
        } else {
            store.active_downloads()?
        };
        while board.running().len() < slots {
            let Some(job) = store.next_queued(|job| board.accepts(job))? else {
                break;
            };
            board.running().insert(job.id.clone(), job.origin);
            let index = match idle.pop() {
                Some(index) => index,
                None => {
                    workers.push(spawn(
                        workers.len(),
                        store.directory.clone(),
                        engine.sessions(),
                        board.clone(),
                        stop.clone(),
                        report.clone(),
                    ));
                    workers.len() - 1
                }
            };
            workers[index]
                .jobs
                .send(job.id)
                .map_err(|_| anyhow::anyhow!("queue_worker_failed"))?;
        }
        let running = board.running().len();
        board.full.store(running >= slots, Ordering::Relaxed);
        if running == 0 && !watch {
            break;
        }
        match finished.recv_timeout(Duration::from_millis(250)) {
            Ok((index, result)) => {
                idle.push(index);
                result?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

/// A worker keeps its own database handle and idle connections between jobs.
fn spawn(
    index: usize,
    directory: PathBuf,
    sessions: Sessions,
    board: Arc<Board>,
    stop: Arc<AtomicBool>,
    report: Sender<(usize, Result<()>)>,
) -> Worker {
    let (jobs, inbox) = channel::<String>();
    let thread = std::thread::spawn(move || {
        let mut engine = None;
        for id in inbox {
            let result = (|| {
                if engine.is_none() {
                    engine = Some(Engine::sharing(Store::open(&directory)?, sessions.clone()));
                }
                run_job(
                    engine.as_ref().expect("engine was opened"),
                    &id,
                    &board,
                    &stop,
                )
            })();
            board.running().remove(&id);
            if report.send((index, result)).is_err() {
                break;
            }
        }
    });
    Worker { jobs, thread }
}

fn run_job(engine: &Engine, id: &str, board: &Arc<Board>, stop: &Arc<AtomicBool>) -> Result<()> {
    let store = &engine.store;
    let policy = store.policy(id)?;
    let global = store.global_speed_limit()?;
    let speed = match (global, policy.speed_limit) {
        (0, n) | (n, 0) => n,
        (a, b) => a.min(b),
    };
    // Downloads that share the line do not each need the full ceiling.
    let connections = if board.running().len() > 1 {
        policy.connections.min(4)
    } else {
        policy.connections
    } as usize;
    let job = store.get(id)?;
    let job_stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (id, board, stop) = (id.to_owned(), board.clone(), stop.clone());
        let (signal, done) = (job_stop.clone(), done.clone());
        let (directory, policy) = (store.directory.clone(), policy.clone());
        std::thread::spawn(move || {
            let Ok(store) = Store::open(&directory) else {
                signal.store(true, Ordering::Relaxed);
                return;
            };
            let started = Instant::now();
            while !done.load(Ordering::Relaxed) {
                if stop.load(Ordering::Relaxed)
                    || !store.queue_running().unwrap_or(false)
                    || policy.deadline.is_some_and(|n| crate::store::now() >= n)
                    || job.replayable
                        && store.has_new_checkpoint(&id, job.durable).unwrap_or(false)
                        && should_yield(&store, &board, &policy, global, started)
                {
                    signal.store(true, Ordering::Relaxed);
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let result = engine.run(
        id,
        RunOptions {
            connections,
            retries: policy.retries as u32,
            speed_limit_bytes: speed,
            adaptive: policy.adaptive,
            recovery_timeout: Duration::from_secs(policy.recovery_timeout_seconds as u64),
            wait_for_recovery: false,
            stop: job_stop,
            ..Default::default()
        },
    );
    done.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    let job = store.get(id)?;
    if job.state == "paused" && job.requested == "run" {
        store.request(id, "queued")?;
    }
    match result {
        Ok(_) => Ok(()),
        Err(error) if error.to_string() == "engine_busy" => {
            std::thread::sleep(Duration::from_millis(250));
            Ok(())
        }
        // An unexpected failure before begin() must not cause an unbounded retry loop.
        Err(error) if matches!(job.state.as_str(), "queued" | "publishing") => Err(error),
        // Transfer errors are recorded on their job; later queued jobs can still proceed.
        Err(_) => Ok(()),
    }
}

/// Saved ranges can stop here and continue later without fetching anything twice.
fn should_yield(
    store: &Store,
    board: &Board,
    policy: &crate::JobPolicy,
    global: u64,
    started: Instant,
) -> bool {
    if !store.queue_open(&policy.queue_name).unwrap_or(false)
        || store
            .global_speed_limit()
            .is_ok_and(|limit| limit != global)
    {
        return true;
    }
    let quantum = Duration::from_secs(30);
    #[cfg(feature = "fault-injection")]
    let quantum = std::env::var("IDMXL_TEST_QUANTUM_MS")
        .ok()
        .and_then(|n| n.parse::<u64>().ok())
        .map(|n| Duration::from_millis(n.clamp(100, 30000)))
        .unwrap_or(quantum);
    // Taking turns inside one queue would only delay every file in it. Other
    // queues, and jobs the user ranked higher, still get their share.
    started.elapsed() >= quantum
        && board.full.load(Ordering::Relaxed)
        && store
            .next_queued(|job| {
                board.accepts(job)
                    && (job.queue != policy.queue_name || job.priority > policy.priority)
            })
            .is_ok_and(|next| next.is_some())
}
