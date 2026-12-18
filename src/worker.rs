//! `planisphere worker`: recurring jobs, scheduled and run through stampeded.
//!
//! On start the worker installs stampeded's schema (unless `worker.migrate` is off),
//! declares its schedules as `worker.owner` (an empty declaration removes the ones it made
//! before), then claims jobs from `worker.queue` one at a time and runs them in-process.
//! Heartbeats, attempts and retries are stampeded's. With `worker.maintenance` on, the
//! process also runs stampeded's scheduler, which turns due schedules into jobs.
//!
//! On SIGTERM or SIGINT a running job gets `worker.shutdown_grace_secs` to finish; after
//! that it is stopped and handed back to the queue with its attempt refunded.
//!
//! With `[worker.vitals]`, stampeded probes the filesystem under the geocoder's `data_dir`
//! (created on start, so the probe reads the filesystem downloads land on) and stops
//! claiming while it is short of space; a running sync is never stopped by it. stampeded
//! logs every pause and resume and records the phase in the worker row's
//! `metadata->'vitals'`.

use rama::telemetry::tracing;
use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Context;
use sqlx::postgres::PgPoolOptions;
use stampeded::{Lease, Maintenance, MaintenanceConfig, PullConfig, Puller, Queue, Queues};
use stampeded::{ScheduleChange, ScheduleSpec, VitalsConfig};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::{Config, FunctionsConfig, GeocoderConfig, WorkerConfig};
use crate::db::Pool;
use crate::geocoder::{self, GeocoderError};

/// The task name of the geocoder sync's jobs.
pub const GEOCODER_SYNC_TASK: &str = "planisphere.geocoder.sync";
/// How long one claim call waits before the loop checks for shutdown again.
const CLAIM_WAIT: Duration = Duration::from_secs(2);
/// Claim poll interval; the jobs are hours apart.
const POLL: Duration = Duration::from_secs(5);
/// How long the puller waits for outcomes to land when it stops.
const STOP_DRAIN: Duration = Duration::from_secs(5);
/// A sync already running on the schema (`geocoder sync` by hand): try again after this.
const BUSY_RETRY: Duration = Duration::from_mins(15);
/// A download refused for disk space: try again after this; space rarely frees itself fast.
const NO_ROOM_RETRY: Duration = Duration::from_hours(1);
/// Geofabrik had not published the extract yet, or was unavailable: try again after this.
/// `-latest` can redirect to a dated file that 404s for hours.
const SOURCE_RETRY: Duration = Duration::from_hours(1);

/// How long a sync that ended in `error` waits before its retry, when the error passes on
/// its own; `None` for a real failure, retried on stampeded's backoff.
pub const fn deferral(error: &GeocoderError) -> Option<Duration> {
    match error {
        GeocoderError::Busy(_) => Some(BUSY_RETRY),
        GeocoderError::NoRoom { .. } => Some(NO_ROOM_RETRY),
        GeocoderError::SourceUnavailable { .. } => Some(SOURCE_RETRY),
        _ => None,
    }
}

/// The geocoder sync's schedule key; schedule keys are unique across owners.
pub fn geocoder_schedule_key(owner: &str) -> String {
    format!("{owner}.geocoder.sync")
}

/// What this worker declares: the geocoder sync, when there are countries to load.
pub fn schedules(config: &Config) -> Vec<ScheduleSpec> {
    let worker = &config.worker;
    if config.geocoder.as_ref().is_none_or(|g| g.countries.is_empty()) {
        return Vec::new();
    }
    let sync = &worker.geocoder_sync;
    vec![
        ScheduleSpec::cron(
            geocoder_schedule_key(&worker.owner),
            &worker.queue,
            GEOCODER_SYNC_TASK,
            &sync.cron,
        )
        .timezone(&sync.timezone)
        .max_attempts(i16::try_from(sync.max_attempts).unwrap_or(i16::MAX))
        .max_interruptions(i16::try_from(sync.max_interruptions).unwrap_or(i16::MAX))
        .expires_in(Duration::from_secs(u64::from(sync.expire_seconds))),
    ]
}

/// Run until SIGTERM or SIGINT.
pub async fn run(config: &Config) -> anyhow::Result<()> {
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(signals(stop));
    run_until(config, stopped).await
}

/// Run until `shutdown` turns `true`.
pub async fn run_until(config: &Config, shutdown: watch::Receiver<bool>) -> anyhow::Result<()> {
    let worker = &config.worker;
    let queue = connect(worker, config).await?;
    let specs = schedules(config);
    let changes = declare(&queue, worker, &specs).await?;
    for ScheduleChange { key, change } in &changes {
        tracing::info!(owner = worker.owner, key, change = change.as_str(), "schedule synced");
    }
    if specs.is_empty() {
        tracing::info!(owner = worker.owner, "no geocoder countries configured: no schedules");
    }

    let tiles = match &config.geocoder {
        Some(_) => {
            let iam = crate::db::iam(&config.database)?;
            let pool = crate::db::pool(&config.database, iam).await?;
            crate::db::probe(&pool).await?;
            Some(pool)
        }
        None => None,
    };

    let vitals = vitals(config).await?;
    let maintenance: Option<JoinHandle<_>> = worker.maintenance.then(|| {
        let maintenance = Maintenance::new(queue.clone(), MaintenanceConfig::default());
        tokio::spawn(maintenance.run(shutdown.clone()))
    });
    let puller = Puller::start(
        queue,
        PullConfig {
            queues: Queues::one(&worker.queue),
            max_leases: 1,
            batch_size: 1,
            poll_interval: POLL,
            tenant_limit: None,
            vitals,
            ..PullConfig::default()
        },
    )
    .await
    .context("registering the worker")?;
    tracing::info!(
        queue = worker.queue,
        owner = worker.owner,
        worker_id = %puller.worker_id(),
        maintenance = worker.maintenance,
        "worker started"
    );

    let mut shutdown = shutdown;
    claim_loop(&puller, config, tiles.as_ref(), &mut shutdown).await;

    let stopped = puller.stop(STOP_DRAIN).await.context("deregistering the worker");
    drop(puller);
    if let Some(handle) = maintenance {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(error = %error, "stampeded maintenance failed"),
            Err(error) => tracing::warn!(error = %error, "stampeded maintenance task died"),
        }
    }
    stopped?;
    tracing::info!("worker stopped");
    Ok(())
}

/// stampeded's vitals for `[worker.vitals]`, watching the geocoder's `data_dir` when there
/// is one. The directory is created first (made absolute against the working directory) so
/// the probe follows it to the filesystem the downloads land on, a symlink or mount point
/// included, rather than to an ancestor's.
async fn vitals(config: &Config) -> anyhow::Result<Option<VitalsConfig>> {
    let Some(settings) = &config.worker.vitals else { return Ok(None) };
    let data_dir: Option<PathBuf> = match &config.geocoder {
        Some(geocoder) => {
            let dir =
                std::path::absolute(geocoder.data_dir()).context("resolving geocoder.data_dir")?;
            tokio::fs::create_dir_all(&dir)
                .await
                .with_context(|| format!("creating geocoder.data_dir {}", dir.display()))?;
            Some(dir)
        }
        None => None,
    };
    let vitals = settings.to_stampeded(data_dir.as_deref());
    tracing::info!(
        data_dir = data_dir.as_ref().map(|d| d.display().to_string()),
        min_free = %settings.min_free,
        resume_free = settings.resume_free.map(|r| r.to_string()),
        thermal_pressure = settings.thermal_pressure,
        headroom_secs = settings.headroom_secs,
        "host vitals watched: claiming pauses while short"
    );
    Ok(Some(vitals))
}

/// The stampeded pool, schema and queue partition.
async fn connect(worker: &WorkerConfig, config: &Config) -> anyhow::Result<Queue> {
    let url = worker.jobs_database_url(&config.database)?;
    let options = PgPoolOptions::new().max_connections(worker.pool_size);
    let pool = stampeded::connect(options, url)
        .await
        .context("connecting to the worker database (worker.database_url)")?;
    if worker.migrate {
        stampeded::schema::migrate(&pool).await.context("installing stampeded's schema")?;
    }
    let queue = Queue::new(pool);
    queue.create_queue(&worker.queue).await.with_context(|| {
        format!(
            "provisioning queue {:?}: is stampeded's schema installed (worker.migrate)?",
            worker.queue
        )
    })?;
    Ok(queue)
}

/// Make `worker.owner`'s schedules exactly `specs`.
pub async fn declare(
    queue: &Queue,
    worker: &WorkerConfig,
    specs: &[ScheduleSpec],
) -> anyhow::Result<Vec<ScheduleChange>> {
    queue
        .sync_schedules(&worker.owner, specs)
        .await
        .with_context(|| format!("declaring the schedules of owner {:?}", worker.owner))
}

/// Claim and run jobs until shutdown. A failing claim (database away) is retried.
async fn claim_loop(
    puller: &Puller,
    config: &Config,
    tiles: Option<&Pool>,
    shutdown: &mut watch::Receiver<bool>,
) {
    loop {
        if *shutdown.borrow() {
            return;
        }
        // Never raced against shutdown: a claim cut short could leave a job claimed and
        // unreported. CLAIM_WAIT bounds how late shutdown is noticed.
        match puller.next(CLAIM_WAIT).await {
            Ok(Some(lease)) => run_job(lease, config, tiles, shutdown).await,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %error, "claiming jobs failed; retrying");
                tokio::select! {
                    _ = shutdown.wait_for(|down| *down) => {}
                    () = tokio::time::sleep(POLL) => {}
                }
            }
        }
    }
}

async fn run_job(
    lease: Lease,
    config: &Config,
    tiles: Option<&Pool>,
    shutdown: &mut watch::Receiver<bool>,
) {
    let job_id = lease.job().id;
    let task = lease.job().task.clone();
    let reported = match (task.as_str(), config.geocoder.as_ref(), tiles) {
        (GEOCODER_SYNC_TASK, Some(geocoder), Some(pool)) => {
            let job = GeocoderJob {
                geocoder,
                functions: &config.functions,
                pool,
                timeout: Duration::from_secs(config.worker.geocoder_sync.job_timeout_secs),
                grace: Duration::from_secs(config.worker.shutdown_grace_secs),
                reserve: config.worker.download_reserve(),
            };
            job.run(lease, shutdown).await
        }
        // Another worker on this queue may handle it: retried on backoff, not discarded.
        (GEOCODER_SYNC_TASK, ..) => {
            tracing::warn!(%job_id, task, "no [geocoder] section in this worker's config");
            lease.fail("no [geocoder] section in this worker's config", None).await
        }
        _ => {
            tracing::warn!(%job_id, task, "no handler for this task");
            lease.fail(&format!("planisphere has no handler for task {task:?}"), None).await
        }
    };
    if let Err(error) = reported {
        tracing::error!(%job_id, task, error = %error, "could not report the job's outcome");
    }
}

struct GeocoderJob<'a> {
    geocoder: &'a GeocoderConfig,
    functions: &'a FunctionsConfig,
    pool: &'a Pool,
    timeout: Duration,
    grace: Duration,
    reserve: stampeded::FreeSpace,
}

impl GeocoderJob<'_> {
    async fn run(
        &self,
        lease: Lease,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), stampeded::Error> {
        let job = lease.job();
        let (job_id, attempt, max_attempts) = (job.id, job.attempt, job.max_attempts);
        let countries = self.geocoder.countries.join(",");
        tracing::info!(%job_id, attempt, max_attempts, countries, "geocoder sync started");
        let started = Instant::now();
        let sync = geocoder::sync(self.geocoder, self.functions, self.pool, self.reserve);
        let outcome =
            finish_unless_stopped(tokio::time::timeout(self.timeout, sync), shutdown, self.grace)
                .await;
        let secs = format!("{:.1}", started.elapsed().as_secs_f64());
        match outcome {
            Some(Ok(Ok(loaded))) => {
                let rows: u64 = loaded.iter().map(|l| l.rows).sum();
                tracing::info!(%job_id, countries, rows, secs, "geocoder sync done");
                lease.complete().await
            }
            Some(Ok(Err(error))) if let Some(retry) = deferral(&error) => {
                let retry_secs = retry.as_secs();
                tracing::warn!(%job_id, countries, retry_secs, error = %error, "geocoder sync deferred");
                lease.fail(&error.to_string(), Some(retry)).await
            }
            Some(Ok(Err(error))) => {
                let error = crate::errors::chain(&error);
                tracing::error!(%job_id, countries, secs, error, "geocoder sync failed");
                lease.fail(&error, None).await
            }
            Some(Err(_)) => {
                let message = format!("geocoder sync ran past {}s", self.timeout.as_secs());
                tracing::error!(%job_id, countries, secs, "{message}");
                lease.time_out(&message).await
            }
            None => {
                tracing::warn!(%job_id, countries, secs, "geocoder sync stopped by shutdown; requeued");
                lease.requeue().await
            }
        }
    }
}

/// `work`'s output, or `None` when shutdown comes first and `work` does not finish within
/// `grace` of it. Dropping `work` is what stops it.
pub async fn finish_unless_stopped<F: Future>(
    work: F,
    shutdown: &mut watch::Receiver<bool>,
    grace: Duration,
) -> Option<F::Output> {
    let mut work = std::pin::pin!(work);
    let signal_gone = tokio::select! {
        output = &mut work => return Some(output),
        gone = async { shutdown.wait_for(|down| *down).await.is_err() } => gone,
    };
    if signal_gone {
        // Nobody left to ask for a shutdown: let the job run its course.
        return Some(work.await);
    }
    tracing::info!(grace_secs = grace.as_secs(), "shutdown requested: waiting for the running job");
    tokio::time::timeout(grace, work).await.ok()
}

#[cfg(unix)]
async fn signals(stop: watch::Sender<bool>) {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        }
        Err(error) => {
            tracing::error!(%error, "cannot install a SIGTERM handler; stop with SIGINT");
            if let Err(error) = tokio::signal::ctrl_c().await {
                tracing::error!(%error, "cannot install a SIGINT handler either");
                return;
            }
        }
    }
    tracing::info!("shutdown signal received");
    stop.send_replace(true);
}

#[cfg(not(unix))]
async fn signals(stop: watch::Sender<bool>) {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "cannot install a Ctrl-C handler");
        return;
    }
    tracing::info!("shutdown signal received");
    stop.send_replace(true);
}

#[cfg(test)]
mod tests;
