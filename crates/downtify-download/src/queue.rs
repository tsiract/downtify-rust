//! The persistent, resumable queue and its bounded-concurrency worker
//! (`RULE-09`, `RULE-10`, `FAIL-102`, `FAIL-103`).
//!
//! Reproduces the coordinator half of `downtify/services/downloads.py` on top of
//! the [`QueueStore`] persistence and the [`QueuePause`] / [`SlotPool`] switches:
//!
//! * the queue is database-backed and restored at startup; unfinished jobs are
//!   re-queued with a staggered ramp-up so a restart doesn't fire every slot at
//!   once;
//! * concurrency is bounded by the slot pool, with the maintenance slots kept
//!   separate;
//! * a job that fails is recorded with why (`FAIL-101`) and the queue carries
//!   on; no slot is ever *failed* for being busy — it simply waits;
//! * progress is pushed through the [`ProgressBus`], never polled.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use downtify_db::store::downloads::{
    LOG_RETENTION_DAYS, OUTCOME_COMPLETED, OUTCOME_FAILED, OUTCOME_SKIPPED,
};
use downtify_db::{DownloadJob, DownloadLog, FailedJob, QueueStore};
use serde_json::Value;

use crate::error::{DownloadError, Result};
use crate::pause::{QueuePause, QueueStatus};
use crate::progress::{
    ProgressBus, ProgressEvent, STATUS_DONE, STATUS_DOWNLOADING, STATUS_ERROR, STATUS_QUEUED,
};
use crate::slots::SlotPool;
use crate::staging::Staging;

/// What the queue needs to run a job beyond the job itself.
#[derive(Debug, Clone)]
pub struct QueueOptions {
    /// The music library root; `None` means a finished file stays where the
    /// runner left it (no delivery through `completed/`).
    pub library_root: Option<PathBuf>,
    /// The `in-progress/` → `completed/` staging.
    pub staging: Staging,
    /// Seconds the downloads get as a head start after a user's Resume, over
    /// other work that waits with `after_resume`.
    pub after_resume: f64,
}

/// How one job ended.
#[derive(Debug, Clone, PartialEq)]
pub enum JobOutcome {
    /// A new file was downloaded and tagged.
    Completed {
        /// The stored library path of the new file.
        filename: String,
        /// The provider that fetched the audio.
        provider: String,
        /// The file size in bytes.
        bytes: i64,
    },
    /// The song was already in the library; nothing was downloaded.
    Skipped {
        /// The stored library path of the existing file.
        filename: String,
        /// The provider that would have fetched it.
        provider: String,
        /// The file size in bytes.
        bytes: i64,
    },
    /// The job failed with a stable reason.
    Failed {
        /// Why it failed (recorded on the failed row).
        message: String,
    },
}

impl JobOutcome {
    /// The download-log outcome for this job.
    pub fn outcome(&self) -> &'static str {
        match self {
            JobOutcome::Completed { .. } => OUTCOME_COMPLETED,
            JobOutcome::Skipped { .. } => OUTCOME_SKIPPED,
            JobOutcome::Failed { .. } => OUTCOME_FAILED,
        }
    }

    /// The stored filename, when there is one.
    pub fn filename(&self) -> &str {
        match self {
            JobOutcome::Completed { filename, .. } | JobOutcome::Skipped { filename, .. } => {
                filename
            }
            JobOutcome::Failed { .. } => "",
        }
    }

    /// The provider, when there is one.
    pub fn provider(&self) -> &str {
        match self {
            JobOutcome::Completed { provider, .. } | JobOutcome::Skipped { provider, .. } => {
                provider
            }
            JobOutcome::Failed { .. } => "",
        }
    }

    /// The file size in bytes, when there is one.
    pub fn bytes(&self) -> i64 {
        match self {
            JobOutcome::Completed { bytes, .. } | JobOutcome::Skipped { bytes, .. } => *bytes,
            JobOutcome::Failed { .. } => 0,
        }
    }
}

/// The boxed future a [`JobRunner`] returns (so the trait stays object-safe and
/// free of `async fn` in trait).
pub type JobFuture<'a> = Pin<Box<dyn Future<Output = Result<JobOutcome>> + Send + 'a>>;

/// Runs one job: resolve, download, tag and deliver. The pipeline owns the
/// queue mechanics; the runner owns the work, so this crate stays free of the
/// tagging and web halves.
pub trait JobRunner: Send + Sync {
    /// Run `job` to an outcome, reporting progress through `progress`.
    fn run<'a>(
        &'a self,
        job: &'a DownloadJob,
        options: &'a QueueOptions,
        progress: &'a ProgressBus,
    ) -> JobFuture<'a>;
}

/// The boxed future a [`QuotaGuard`] returns (so the trait stays object-safe
/// and free of `async fn` in trait).
pub type QuotaFuture<'a> = Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;

/// Decides whether a download may start for the accounts behind it
/// (`SEC-AUTH-11`): every one of them being out of space refuses it. The queue
/// owns the mechanics but not the quotas store, so this stays a trait the
/// server implements over its own stores.
pub trait QuotaGuard: Send + Sync {
    /// Why a job for `user_ids` may not start, or `None` when it may. MUST be
    /// **fail-open**: a quota hiccup returns `None` and never blocks a
    /// download.
    fn refusal<'a>(&'a self, user_ids: &'a [i64]) -> QuotaFuture<'a>;
}

/// What a [`DownloadQueue::restore`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// How many unfinished jobs were picked back up.
    pub restored: usize,
    /// Whether the queue came back paused.
    pub paused: bool,
}

/// The download queue: the switches, the slot pool, the persistence and the
/// bounded-concurrency worker.
#[derive(Clone)]
pub struct DownloadQueue {
    store: QueueStore,
    log: DownloadLog,
    pause: Arc<QueuePause>,
    pool: Arc<SlotPool>,
    progress: Arc<ProgressBus>,
    options: Arc<QueueOptions>,
    runner: Arc<dyn JobRunner>,
    /// Whether a job may start, asked before every job runs (`SEC-AUTH-11`);
    /// `None` when the server wires no quotas at all.
    quota: Option<Arc<dyn QuotaGuard>>,
    jobs: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
}

impl DownloadQueue {
    /// Build the queue.
    pub fn new(
        store: QueueStore,
        log: DownloadLog,
        pause: Arc<QueuePause>,
        pool: Arc<SlotPool>,
        progress: Arc<ProgressBus>,
        options: QueueOptions,
        runner: Arc<dyn JobRunner>,
    ) -> Self {
        DownloadQueue {
            store,
            log,
            pause,
            pool,
            progress,
            options: Arc::new(options),
            runner,
            quota: None,
            jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Hand the queue the guard it asks before every job starts (`SEC-AUTH-11`).
    /// Consumes and returns the queue, so it chains off [`Self::new`].
    pub fn with_quota_guard(mut self, guard: Arc<dyn QuotaGuard>) -> Self {
        self.quota = Some(guard);
        self
    }

    /// The queue switch.
    pub fn pause_switch(&self) -> &Arc<QueuePause> {
        &self.pause
    }

    /// The slot pool.
    pub fn slots(&self) -> &Arc<SlotPool> {
        &self.pool
    }

    /// The current switch state, for the `queue_state` event.
    pub fn status(&self) -> QueueStatus {
        self.pause.status()
    }

    /// Restore the saved queue at startup: pick the unfinished jobs back up,
    /// come back paused when the switch was saved so, and stagger the first
    /// wave of starts (`FAIL-102`).
    pub async fn restore(&self) -> Result<RestoreReport> {
        let rows = self.store.rows().await?;
        let paused = self.store.paused().await?;
        if paused {
            self.pause.pause();
        } else {
            self.pause.resume(0);
        }
        if !rows.is_empty() {
            self.pause.stagger(self.pool.parallel());
        }
        let restored = rows.len();
        for job in rows {
            self.start(job, false);
        }
        Ok(RestoreReport { restored, paused })
    }

    /// Save `jobs` at the end of the queue and start them.
    pub async fn submit(&self, jobs: Vec<DownloadJob>, maintenance: bool) -> Result<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        self.store.add(&jobs).await?;
        for job in jobs {
            self.start(job, maintenance);
        }
        Ok(())
    }

    /// The saved, unfinished jobs, first queued first.
    pub async fn pending(&self) -> Result<Vec<DownloadJob>> {
        self.store.rows().await.map_err(DownloadError::from)
    }

    /// The saved failed jobs, oldest failure first.
    pub async fn failed(&self) -> Result<Vec<FailedJob>> {
        self.store.failed_rows().await.map_err(DownloadError::from)
    }

    /// Drop the jobs with these ids from the pending queue, and stop any that
    /// are running.
    pub async fn forget(&self, song_ids: &[String]) -> Result<()> {
        for song_id in song_ids {
            self.cancel(song_id);
        }
        self.store
            .forget(song_ids)
            .await
            .map_err(DownloadError::from)
    }

    /// Empty the pending queue and stop everything running.
    pub async fn clear(&self) -> Result<()> {
        let ids: Vec<String> = self
            .jobs
            .lock()
            .expect("jobs lock")
            .keys()
            .cloned()
            .collect();
        for song_id in &ids {
            self.cancel(song_id);
        }
        self.store.clear().await.map_err(DownloadError::from)
    }

    /// Empty the failed list.
    pub async fn clear_failed(&self) -> Result<()> {
        self.store.clear_failed().await.map_err(DownloadError::from)
    }

    /// Drop the jobs with these ids from the failed list.
    pub async fn forget_failed(&self, song_ids: &[String]) -> Result<()> {
        self.store
            .forget_failed(song_ids)
            .await
            .map_err(DownloadError::from)
    }

    /// Put every saved failed job back in the queue; how many were moved.
    pub async fn retry_failed(&self) -> Result<u64> {
        let moved = self.store.requeue_failed().await?;
        if moved > 0 {
            for job in self.store.rows().await? {
                self.start(job, false);
            }
        }
        Ok(moved)
    }

    /// Pause the queue and remember it.
    pub async fn pause(&self) -> Result<()> {
        self.pause.pause();
        self.store
            .set_paused(true)
            .await
            .map_err(DownloadError::from)
    }

    /// Resume the queue, staggering the starts that follow, and remember it.
    pub async fn resume(&self) -> Result<()> {
        self.pause.resume(self.pool.parallel());
        self.store
            .set_paused(false)
            .await
            .map_err(DownloadError::from)
    }

    /// Whether the queue is paused right now.
    pub fn paused(&self) -> bool {
        self.pause.paused()
    }

    /// Drop rows older than `days` from the download log.
    pub async fn prune_log(&self, days: i64) -> Result<u64> {
        self.log.prune(days).await.map_err(DownloadError::from)
    }

    /// Prune the log at its default retention (`LOG_RETENTION_DAYS`).
    pub async fn prune_log_default(&self) -> Result<u64> {
        self.prune_log(LOG_RETENTION_DAYS).await
    }

    /// Start one job if it is not already running.
    fn start(&self, job: DownloadJob, maintenance: bool) {
        let song_id = job.song_id.clone();
        {
            let jobs = self.jobs.lock().expect("jobs lock");
            if jobs.contains_key(&song_id) {
                return;
            }
        }
        let this = self.clone();
        let handle = tokio::spawn(async move {
            this.work(job, maintenance).await;
        });
        self.jobs.lock().expect("jobs lock").insert(song_id, handle);
    }

    /// Stop a running job (its staging folder is removed on drop, so no partial
    /// file is left behind).
    fn cancel(&self, song_id: &str) {
        if let Some(handle) = self.jobs.lock().expect("jobs lock").remove(song_id) {
            handle.abort();
        }
    }

    /// The body of one spawned job: run it, then drop it from the running set.
    async fn work(&self, job: DownloadJob, maintenance: bool) {
        let song_id = job.song_id.clone();
        self.execute(&job, maintenance).await;
        self.jobs.lock().expect("jobs lock").remove(&song_id);
    }

    /// Run one job in the caller's task and answer its outcome — the awaiting
    /// path `POST /api/download/url` needs, which returns the stored filename.
    /// The job is saved first, so the queue view sees it while it runs.
    pub async fn run_now(&self, job: DownloadJob, maintenance: bool) -> Result<JobOutcome> {
        self.store.add(std::slice::from_ref(&job)).await?;
        Ok(self.execute(&job, maintenance).await)
    }

    /// Hold a slot, wait out the switches, run the runner and record how it
    /// ended. Shared by the spawned path ([`Self::work`]) and the awaiting one
    /// ([`Self::run_now`]).
    async fn execute(&self, job: &DownloadJob, maintenance: bool) -> JobOutcome {
        let song_id = job.song_id.clone();
        let users = job.user_ids.clone();
        if self.pause.blocked() {
            self.report(&song_id, &job.song, &users, 0.0, "", "", "", STATUS_QUEUED);
        }
        // A waiting job keeps its slot, so take the slot first (like the
        // Python `async with sem` around `queue_turn`).
        let _slot = self.pool.acquire(maintenance, false).await;
        self.pause.wait_for_start(maintenance).await;
        self.report(
            &song_id,
            &job.song,
            &users,
            0.0,
            "",
            "",
            "",
            STATUS_DOWNLOADING,
        );

        // Out of space: refused when it starts, not only when it was asked for
        // (`SEC-AUTH-11a`) — a batch tolerates a quota that filled up while it
        // waited, and the job lands on the failed list like any other.
        if let Some(guard) = &self.quota
            && let Some(message) = guard.refusal(&users).await
        {
            self.record_failure(job, &message).await;
            return JobOutcome::Failed { message };
        }

        let progress = self.progress.clone();
        let outcome = self
            .pause
            .running(maintenance, self.runner.run(job, &self.options, &progress))
            .await;

        match outcome {
            Ok(JobOutcome::Completed {
                filename,
                provider,
                bytes,
            }) => {
                let _ = self.store.forget(std::slice::from_ref(&song_id)).await;
                let _ = self
                    .log
                    .record(OUTCOME_COMPLETED, &provider, bytes, &filename)
                    .await;
                self.report(
                    &song_id,
                    &job.song,
                    &users,
                    100.0,
                    "Done",
                    &provider,
                    &filename,
                    STATUS_DONE,
                );
                JobOutcome::Completed {
                    filename,
                    provider,
                    bytes,
                }
            }
            Ok(JobOutcome::Skipped {
                filename,
                provider,
                bytes,
            }) => {
                let _ = self.store.forget(std::slice::from_ref(&song_id)).await;
                let _ = self
                    .log
                    .record(OUTCOME_SKIPPED, &provider, bytes, &filename)
                    .await;
                self.report(
                    &song_id,
                    &job.song,
                    &users,
                    100.0,
                    "Done",
                    &provider,
                    &filename,
                    STATUS_DONE,
                );
                JobOutcome::Skipped {
                    filename,
                    provider,
                    bytes,
                }
            }
            Ok(JobOutcome::Failed { message }) => {
                self.record_failure(job, &message).await;
                JobOutcome::Failed { message }
            }
            Err(err) => {
                let message = err.to_string();
                self.record_failure(job, &message).await;
                JobOutcome::Failed { message }
            }
        }
    }

    /// Record a failed job (`FAIL-101`) and tell its waiters.
    async fn record_failure(&self, job: &DownloadJob, message: &str) {
        if let Err(err) = self.store.save_failed(job, message).await {
            tracing::warn!(song_id = %job.song_id, "could not save the failed download: {err}");
        }
        // The job leaves the pending queue like a finished one (Python's
        // `_run_download` always `_forget_pending` in its `finally`); only the
        // failed list holds it now, so Retry can bring it back.
        let _ = self.store.forget(std::slice::from_ref(&job.song_id)).await;
        let _ = self
            .log
            .record(OUTCOME_FAILED, "", 0, job.song_id.as_str())
            .await;
        self.report(
            &job.song_id,
            &job.song,
            &job.user_ids,
            0.0,
            message,
            "",
            "",
            STATUS_ERROR,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &self,
        song_id: &str,
        song: &Value,
        users: &[i64],
        progress: f64,
        message: &str,
        provider: &str,
        filename: &str,
        status: &str,
    ) {
        self.progress.publish(
            ProgressEvent::new(song_id, song.clone(), status)
                .with_progress(progress)
                .with_message(message)
                .with_provider(provider)
                .with_filename(filename)
                .with_users(users.to_vec()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::Db;
    use downtify_db::backend::DatabaseSettings;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-queue-rs-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn options(dir: &std::path::Path) -> QueueOptions {
        QueueOptions {
            library_root: None,
            staging: Staging::new(dir.join("ytdlp")),
            after_resume: 0.0,
        }
    }

    async fn build(runner: Arc<dyn JobRunner>, parallel: i64) -> (DownloadQueue, PathBuf) {
        let dir = temp("q");
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = QueueStore::new(db.clone());
        let log = DownloadLog::new(db);
        store.ensure_schema().await.unwrap();
        log.ensure_schema().await.unwrap();

        let settings_dir = temp("s");
        std::fs::create_dir_all(&settings_dir).unwrap();
        let settings = downtify_core::settings::Settings::load(&settings_dir);
        settings.set("max_parallel_downloads", Value::from(parallel));
        let settings = Arc::new(settings);

        let pause = Arc::new(QueuePause::new());
        let pool = Arc::new(SlotPool::new(settings, pause.clone()));
        let queue = DownloadQueue::new(
            store,
            log,
            pause,
            pool,
            Arc::new(ProgressBus::new()),
            options(&dir),
            runner,
        );
        (queue, dir)
    }

    fn job(song_id: &str, users: &[i64]) -> DownloadJob {
        DownloadJob {
            song_id: song_id.to_string(),
            song: serde_json::json!({ "id": song_id, "name": "Song" }),
            options: serde_json::json!({}),
            user_ids: users.to_vec(),
        }
    }

    /// A runner that always completes after a short sleep, counting runs.
    struct Completing {
        runs: Arc<AtomicUsize>,
    }

    impl JobRunner for Completing {
        fn run<'a>(
            &'a self,
            job: &'a DownloadJob,
            _options: &'a QueueOptions,
            _progress: &'a ProgressBus,
        ) -> JobFuture<'a> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let song_id = job.song_id.clone();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(2)).await;
                Ok(JobOutcome::Completed {
                    filename: format!("Songs/{song_id}.mp3"),
                    provider: "youtube".to_string(),
                    bytes: 1234,
                })
            })
        }
    }

    /// A runner that always fails.
    struct Failing;

    impl JobRunner for Failing {
        fn run<'a>(
            &'a self,
            _job: &'a DownloadJob,
            _options: &'a QueueOptions,
            _progress: &'a ProgressBus,
        ) -> JobFuture<'a> {
            Box::pin(async move {
                Ok(JobOutcome::Failed {
                    message: "no acceptable match".to_string(),
                })
            })
        }
    }

    /// A quota guard that always refuses with the given message.
    struct RefusingQuota {
        message: String,
    }

    impl QuotaGuard for RefusingQuota {
        fn refusal<'a>(&'a self, _user_ids: &'a [i64]) -> QuotaFuture<'a> {
            let message = self.message.clone();
            Box::pin(async move { Some(message) })
        }
    }

    #[tokio::test]
    async fn a_submitted_job_runs_then_leaves_the_queue() {
        let runs = Arc::new(AtomicUsize::new(0));
        let (queue, dir) = build(Arc::new(Completing { runs: runs.clone() }), 2).await;

        queue.submit(vec![job("a", &[1])], false).await.unwrap();
        // Eventually it finishes and leaves the pending queue.
        for _ in 0..100 {
            if queue.pending().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(queue.pending().await.unwrap().is_empty());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_failed_job_is_recorded_and_the_queue_carries_on() {
        let (queue, dir) = build(Arc::new(Failing), 2).await;
        queue.submit(vec![job("a", &[1])], false).await.unwrap();
        // Wait for the whole transition, not just the failed row: `record_failure`
        // saves the failed row before it forgets the pending one, so seeing the
        // failed list filled does not yet mean the job has left `pending`.
        for _ in 0..100 {
            if !queue.failed().await.unwrap().is_empty()
                && queue.pending().await.unwrap().is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let failed = queue.failed().await.unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].song_id, "a");
        assert_eq!(failed[0].message, "no acceptable match");
        // The queue itself is empty; only the failed list holds it.
        assert!(queue.pending().await.unwrap().is_empty());

        // Retry puts it back and runs it again.
        assert_eq!(queue.retry_failed().await.unwrap(), 1);
        for _ in 0..100 {
            if !queue.failed().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(queue.failed().await.unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_started_job_is_refused_when_the_account_is_out_of_space() {
        let runs = Arc::new(AtomicUsize::new(0));
        let (queue, dir) = build(Arc::new(Completing { runs: runs.clone() }), 2).await;
        let queue = queue.with_quota_guard(Arc::new(RefusingQuota {
            message: "Storage quota reached".to_string(),
        }));

        let outcome = queue.run_now(job("a", &[7]), false).await.unwrap();
        match outcome {
            JobOutcome::Failed { message } => {
                assert!(message.contains("Storage quota reached"), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        // The downloader was never asked to run it.
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        // It lands on the failed list like any other failure, and leaves the
        // pending queue.
        let failed = queue.failed().await.unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].song_id, "a");
        assert!(failed[0].message.contains("Storage quota reached"));
        assert!(queue.pending().await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_picks_the_saved_queue_back_up_paused() {
        let runs = Arc::new(AtomicUsize::new(0));
        let (queue, dir) = build(Arc::new(Completing { runs: runs.clone() }), 3).await;
        // A restart left two jobs saved and the switch saved paused.
        queue
            .store
            .add(&[job("a", &[]), job("b", &[])])
            .await
            .unwrap();
        queue.store.set_paused(true).await.unwrap();

        let report = queue.restore().await.unwrap();
        assert_eq!(report.restored, 2);
        assert!(report.paused);
        assert!(queue.paused());
        // Held: nothing ran while paused.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pause_and_resume_round_trip_through_the_store() {
        let (queue, dir) = build(Arc::new(Failing), 2).await;
        assert!(!queue.paused());
        queue.pause().await.unwrap();
        assert!(queue.paused());
        assert!(queue.store.paused().await.unwrap());
        queue.resume().await.unwrap();
        assert!(!queue.paused());
        assert!(!queue.store.paused().await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_paused_queue_holds_a_new_job_until_resumed() {
        let runs = Arc::new(AtomicUsize::new(0));
        let (queue, dir) = build(Arc::new(Completing { runs: runs.clone() }), 2).await;
        queue.pause().await.unwrap();
        queue.submit(vec![job("a", &[])], false).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Held: the runner never ran.
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert_eq!(queue.pending().await.unwrap().len(), 1);

        queue.resume().await.unwrap();
        for _ in 0..100 {
            if queue.pending().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcomes_map_to_the_download_log() {
        assert_eq!(
            JobOutcome::Completed {
                filename: "x".into(),
                provider: "y".into(),
                bytes: 1
            }
            .outcome(),
            OUTCOME_COMPLETED
        );
        assert_eq!(
            JobOutcome::Failed {
                message: "x".into()
            }
            .outcome(),
            OUTCOME_FAILED
        );
    }
}
