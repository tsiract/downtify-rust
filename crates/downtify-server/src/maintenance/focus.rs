//! Focus mode: normal downloads wait while the maintenance queue works.
//!
//! Ports `downtify/maintenance/focus.py`. While it is on, normal downloads and
//! watch checks wait and the running job gets every download slot. It never
//! starts, queues or moves a job, and it ends by itself once the queue has been
//! empty for a moment.
//!
//! Focus has its own hold ([`QueuePause::focus_on`]) beside the ordinary pause.
//! A pause the user made before it is taken over while it is on, because the
//! jobs that download wait for that one too, and put back at its end. A pause by
//! the disk guard, the slskd outage guard or the Doctor is never touched.
//!
//! The state is one saved row ([`KEY`]). It is written before a pause is taken
//! over, and a pause is put back before the row says Focus is off, so a stop in
//! between never loses the user's pause.
//!
//! Two Rust notes, both faithful in effect:
//!
//! - `downtify-download`'s [`SlotPool`](downtify_download::SlotPool) has no
//!   `refresh()` (the pool re-reads its caps from [`QueuePause::focused`] on the
//!   next acquire), so the Python `slots.refresh()` calls are noted where they
//!   stood and do nothing here;
//! - the coordinator is handed to [`Focus::turn_on`]/[`Focus::tick`] as a
//!   [`Line`] instead of being read from a module variable, so a test can stand
//!   a double in for it (the Python tests swap
//!   `coordinator_module.coordinator`). The routes pass
//!   [`coordinator::coordinator`]'s value.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};

use super::coordinator::{self, Clock, Coordinator, Emit};
use crate::downloads_service::{self, FailureLog, FocusStore};

/// The saved row, in `download_queue_state` (`KEY`).
pub const KEY: &str = "maintenance_focus";
/// The queue must have been empty this long: some jobs queue their next step
/// only once they are done (`IDLE_SECONDS`).
pub const IDLE_SECONDS: f64 = 15.0;
/// A job paused by hand this long ends Focus: downloads would wait for it
/// (`PAUSED_JOB_SECONDS`).
pub const PAUSED_JOB_SECONDS: f64 = 600.0;

/// The put-back text when downloads stay paused (`_STAYS`).
const STAYS: &str = "Downloads stay paused, as they were.";

/// The state could not be saved, so Focus stays off (`NotSaved`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotSaved;

impl std::fmt::Display for NotSaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Focus mode could not be saved")
    }
}

impl std::error::Error for NotSaved {}

/// The saved state (`_State`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State {
    on: bool,
    since: Option<String>,
    /// A job has run since Focus was turned on.
    ran: bool,
    done: i64,
    failed: i64,
    /// Downloads are paused again when Focus ends. Saved with `on` false, the
    /// put-back pause itself could not be saved yet.
    restore_pause: bool,
}

impl State {
    /// `asdict(state)`: the row's six keys.
    fn to_value(&self) -> Value {
        json!({
            "on": self.on,
            "since": self.since,
            "ran": self.ran,
            "done": self.done,
            "failed": self.failed,
            "restore_pause": self.restore_pause,
        })
    }
}

/// `_read`: the saved row; anything unreadable means off.
fn read(raw: Option<&str>) -> State {
    let Some(raw) = raw else {
        return State::default();
    };
    let data: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let Value::Object(data) = data else {
        tracing::warn!("Focus mode: the saved state is unreadable; off");
        return State::default();
    };

    let count = |name: &str| -> i64 {
        match data.get(name) {
            Some(Value::Number(number)) if number.as_i64().is_some_and(|value| value > 0) => {
                number.as_i64().unwrap_or(0)
            }
            _ => 0,
        }
    };

    let restore_pause = data.get("restore_pause") == Some(&Value::Bool(true));
    if data.get("on") != Some(&Value::Bool(true)) {
        return State {
            restore_pause,
            ..Default::default()
        };
    }
    let since = match data.get("since") {
        Some(Value::String(text)) => Some(text.clone()),
        _ => None,
    };
    State {
        on: true,
        since,
        ran: data.get("ran") == Some(&Value::Bool(true)),
        done: count("done"),
        failed: count("failed"),
        restore_pause,
    }
}

/// `_users_pause`: whether downloads are paused, and by the user.
pub fn users_pause(state: &crate::AppState) -> bool {
    state.queue_pause.paused() && !downloads_service::paused_by_feature(state)
}

/// The coordinator surface Focus asks (the Python tests' `FakeCoordinator`).
pub trait Line: Send + Sync {
    /// `idle`: nothing waits and nothing runs.
    fn idle(&self) -> bool;
    /// `working`: a job runs.
    fn working(&self) -> bool;
    /// `paused_job`: the title of the job that holds the turn while paused.
    fn paused_job(&self) -> Option<String>;
    /// `take_ended`: the states of the runs that ended since the last call.
    fn take_ended(&self) -> Vec<String>;
    /// `touch`: the page was just served.
    fn touch(&self);
    /// `set_paused`: pause or resume the line.
    fn set_paused(&self, paused: bool);
    /// `paused`: whether the line is paused by hand.
    fn paused(&self) -> bool;
    /// `pause_changes`: how often the pause was set or lifted.
    fn pause_changes(&self) -> u64;
}

impl Line for Coordinator {
    fn idle(&self) -> bool {
        Coordinator::idle(self)
    }
    fn working(&self) -> bool {
        Coordinator::working(self)
    }
    fn paused_job(&self) -> Option<String> {
        Coordinator::paused_job(self)
    }
    fn take_ended(&self) -> Vec<String> {
        Coordinator::take_ended(self)
    }
    fn touch(&self) {
        Coordinator::touch(self);
    }
    fn set_paused(&self, paused: bool) {
        Coordinator::set_paused(self, paused);
    }
    fn paused(&self) -> bool {
        Coordinator::paused(self)
    }
    fn pause_changes(&self) -> u64 {
        Coordinator::pause_changes(self)
    }
}

/// The mutable state under the lock.
struct Inner {
    state: State,
    /// The row in the database isn't [`Inner::state`]: tried again at the next
    /// tick. Likewise the ordinary pause.
    unsaved: bool,
    pause_unsaved: bool,
    write_log: FailureLog,
    idle_since: Option<f64>,
    job_paused_since: Option<f64>,
}

/// The switch. Every change takes [`Focus::lock`], so a click and the tick never
/// cross. [`Focus::keep_paused_after`] and [`Focus::resume_downloads`] don't wait
/// for it: they note the user's last word on downloads at once (`Focus`).
pub struct Focus {
    clock: Clock,
    emit: Emit,
    lock: tokio::sync::Mutex<()>,
    inner: Mutex<Inner>,
}

impl Default for Focus {
    fn default() -> Self {
        Focus::new()
    }
}

impl Focus {
    /// The one switch of this process, with the real clock and notification
    /// sink (`Focus()`).
    pub fn new() -> Self {
        Focus::with_clock(Arc::new(monotonic))
    }

    /// Build with a clock (`Focus(clock=…)`).
    pub fn with_clock(clock: Clock) -> Self {
        Focus {
            clock,
            emit: Arc::new(crate::notifications::emit),
            lock: tokio::sync::Mutex::new(()),
            inner: Mutex::new(Inner {
                state: State::default(),
                unsaved: false,
                pause_unsaved: false,
                write_log: FailureLog::new("Focus mode: could not save its state"),
                idle_since: None,
                job_paused_since: None,
            }),
        }
    }

    /// Set the notification sink (the Python tests replace
    /// `notifications.emit`).
    pub fn with_emit(mut self, emit: Emit) -> Self {
        self.emit = emit;
        self
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state as it stands (`self._state`).
    fn state(&self) -> State {
        self.inner().state.clone()
    }

    // -- saving ----------------------------------------------------------

    /// `restore`: at startup, right after the saved pause and before anything
    /// can download, hold downloads again if Focus was on.
    pub async fn restore(&self, state: &crate::AppState, store: &dyn FocusStore) {
        let saved = match store.state_value(KEY).await {
            Ok(value) => value,
            Err(err) => {
                tracing::error!("Focus mode: could not read its state: {err}");
                None
            }
        };
        self.inner().state = read(saved.as_deref());
        if self.state().on {
            state.queue_pause.focus_on();
            tracing::info!("Focus mode is on, as before the restart");
            return;
        }
        state.queue_pause.focus_off();
        if self.state().restore_pause {
            state.queue_pause.pause();
            self.inner().pause_unsaved = true;
        }
    }

    /// `_write`: save one state; whether that worked.
    async fn write(&self, store: &dyn FocusStore, state: &State) -> bool {
        let text = state.to_value().to_string();
        match store.set_state_value(KEY, &text).await {
            Ok(()) => {
                self.inner().write_log.worked();
                true
            }
            Err(err) => {
                self.inner().write_log.failed(&err);
                false
            }
        }
    }

    /// `_save`: write [`Inner::state`], noting a failure for the next tick.
    async fn save(&self, store: &dyn FocusStore) {
        // Cleared first: keep_paused_after may set it during the write.
        self.inner().unsaved = false;
        let state = self.state();
        if !self.write(store, &state).await {
            self.inner().unsaved = true;
        }
    }

    /// `_catch_up`: save what could not be saved before.
    async fn catch_up(&self, app: &crate::AppState, store: &dyn FocusStore) {
        if self.inner().pause_unsaved {
            let saved = downloads_service::save_pause(app, store).await;
            self.inner().pause_unsaved = !saved;
        }
        let state = self.state();
        if !state.on && state.restore_pause && !self.inner().pause_unsaved {
            // The put-back pause is saved by itself now.
            self.inner().state = State::default();
            self.inner().unsaved = true;
        }
        if self.inner().unsaved {
            self.save(store).await;
        }
    }

    // -- switching -------------------------------------------------------

    /// `turn_on`: hold normal downloads; [`NotSaved`] when that can't be saved.
    /// Already on, nothing changes.
    pub async fn turn_on(
        &self,
        state: &crate::AppState,
        store: &dyn FocusStore,
        line: Option<&dyn Line>,
    ) -> Result<Value, NotSaved> {
        let line_changes = line.map(|line| line.pause_changes()).unwrap_or(0);
        let _guard = self.lock.lock().await;
        if self.state().on {
            return Ok(self.view(state));
        }
        let mut fresh = State {
            on: true,
            since: Some(now_iso()),
            ..Default::default()
        };
        let mut taking;
        loop {
            taking = users_pause(state);
            fresh.restore_pause = taking || self.state().restore_pause;
            if !self.write(store, &fresh).await {
                // An earlier round may have saved "on".
                self.inner().unsaved = true;
                return Err(NotSaved);
            }
            let now = users_pause(state);
            let owed = now || self.state().restore_pause;
            if taking == now && fresh.restore_pause == owed {
                break;
            }
            // Paused or resumed during the save: the row must say so. Resuming
            // may only have cleared a pause still owed.
        }
        {
            let mut inner = self.inner();
            inner.state = fresh;
            inner.unsaved = false;
            inner.idle_since = None;
            inner.job_paused_since = None;
        }
        state.queue_pause.focus_on();
        if let Some(line) = line {
            line.take_ended(); // these ended before Focus
        }
        if taking {
            state.queue_pause.resume(0);
            let saved = downloads_service::save_pause(state, store).await;
            self.inner().pause_unsaved = !saved;
        }
        // slots.refresh() — no `refresh()` on the Rust `SlotPool`.
        if let Some(line) = line
            && line.paused()
            // Paused since this was asked for: that click wins.
            && line.pause_changes() == line_changes
        {
            line.set_paused(false);
        }
        tracing::info!("Focus mode is on");
        tell(state);
        self.notify(
            "Focus mode is on",
            "Normal downloads and watch checks wait until the queue is empty.",
        );
        Ok(self.view(state))
    }

    /// `turn_off`: let downloads go on, unless they stay paused for another
    /// reason. `reason`: `done`, `admin`, `queue_paused`, `downloads_resumed`,
    /// `job_paused` or `unavailable`. Already off, nothing changes.
    pub async fn turn_off(
        &self,
        state: &crate::AppState,
        store: &dyn FocusStore,
        reason: &str,
    ) -> Value {
        let _guard = self.lock.lock().await;
        self.end(state, store, reason, "").await;
        self.view(state)
    }

    /// `_end`: put back the user's pause and turn Focus off.
    async fn end(&self, app: &crate::AppState, store: &dyn FocusStore, reason: &str, job: &str) {
        let before = self.state();
        if !before.on {
            if self.inner().unsaved {
                self.save(store).await;
            }
            return;
        }
        let mut owed = false;
        // Also after a resume by hand, which cleared it: set again, the user
        // paused downloads since.
        if before.restore_pause {
            // First, so that no download slips through. It is the user's from
            // here: no feature may lift it later.
            downloads_service::admin_took_over(app);
            // Only the flag: the running Library upgrade goes on.
            app.queue_pause.pause();
            let saved = downloads_service::save_pause(app, store).await;
            self.inner().pause_unsaved = !saved;
            // Not when the user resumed meanwhile.
            owed = self.inner().pause_unsaved && app.queue_pause.paused();
        }
        {
            let mut inner = self.inner();
            inner.state = State {
                restore_pause: owed,
                ..Default::default()
            };
            inner.idle_since = None;
            inner.job_paused_since = None;
        }
        app.queue_pause.focus_off();
        self.save(store).await;
        // slots.refresh() — no `refresh()` on the Rust `SlotPool`.
        tracing::info!("Focus mode is off ({reason})");
        tell(app);
        let paused = app.queue_pause.paused();
        if reason == "done" {
            let mut title = "Focus finished".to_string();
            if before.done != 0 || before.failed != 0 {
                let jobs = if before.done == 1 { "job" } else { "jobs" };
                title.push_str(&format!(": {} {jobs} done", before.done));
            }
            if before.failed != 0 {
                title.push_str(&format!(", {} failed", before.failed));
            }
            self.notify(
                &title,
                if paused {
                    STAYS
                } else {
                    "Downloads have resumed."
                },
            );
        } else if reason == "job_paused" {
            let tail = if paused {
                format!(". {STAYS}")
            } else {
                ", so downloads have resumed.".to_string()
            };
            self.notify(
                "Focus mode turned off",
                &format!("{job} has been paused for 10 minutes{tail}"),
            );
        }
    }

    /// `keep_paused_after`: the user paused downloads during Focus: they stay
    /// paused when it ends.
    pub fn keep_paused_after(&self) {
        let mut inner = self.inner();
        if inner.state.on && !inner.state.restore_pause {
            inner.state.restore_pause = true;
            inner.unsaved = true;
        }
    }

    /// `resume_downloads`: the user resumed downloads: no pause comes back.
    /// Focus itself still holds them until [`Focus::turn_off`].
    pub fn resume_downloads(&self, app: &crate::AppState) {
        {
            let mut inner = self.inner();
            if inner.state.restore_pause {
                inner.state.restore_pause = false;
                inner.unsaved = true;
            }
        }
        app.queue_pause.resume(0);
    }

    // -- the loop --------------------------------------------------------

    /// `tick`: after each look of the coordinator: count what ended, and end
    /// Focus once the queue is empty or held up.
    pub async fn tick(&self, app: &crate::AppState, store: &dyn FocusStore, line: &dyn Line) {
        let _guard = self.lock.lock().await;
        let ended = line.take_ended();
        if self.state().on {
            let done = ended
                .iter()
                .filter(|state| state.as_str() == "done")
                .count() as i64;
            let failed = ended
                .iter()
                .filter(|state| state.as_str() == "failed")
                .count() as i64;
            let working = line.working();
            let mut inner = self.inner();
            inner.state.done += done;
            inner.state.failed += failed;
            if !ended.is_empty() || (!inner.state.ran && working) {
                inner.state.ran = true;
                inner.unsaved = true;
            }
        }
        self.catch_up(app, store).await;
        if !self.state().on {
            return;
        }
        // Otherwise an empty queue is looked at only every 30 s.
        line.touch();
        if line.paused() {
            // Stopped halfway through pausing the queue.
            self.end(app, store, "queue_paused", "").await;
            return;
        }
        let now = (self.clock)();
        if !(self.state().ran && line.idle()) {
            self.inner().idle_since = None;
        } else if self.inner().idle_since.is_none() {
            self.inner().idle_since = Some(now);
        } else if now - self.inner().idle_since.unwrap_or(now) >= IDLE_SECONDS {
            self.end(app, store, "done", "").await;
            return;
        }
        let job = if app.queue_pause.paused() {
            None
        } else {
            line.paused_job()
        };
        match job {
            None => self.inner().job_paused_since = None,
            Some(job) => {
                if self.inner().job_paused_since.is_none() {
                    self.inner().job_paused_since = Some(now);
                } else if now - self.inner().job_paused_since.unwrap_or(now) >= PAUSED_JOB_SECONDS {
                    self.end(app, store, "job_paused", &job).await;
                }
            }
        }
    }

    // -- reading ---------------------------------------------------------

    /// `view`: what the page reads.
    pub fn view(&self, state: &crate::AppState) -> Value {
        let current = self.state();
        json!({
            "on": current.on,
            "since": current.since,
            "done": current.done,
            "failed": current.failed,
            "waiting_for_job": current.on && !current.ran,
            "downloads_stay_paused": current.restore_pause || state.queue_pause.paused(),
        })
    }

    /// `_notify`: send a notification through the coordinator's event.
    fn notify(&self, title: &str, text: &str) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.emit)(coordinator::EVENT, title, text);
        }));
    }
}

/// `_tell`: send everyone the new queue state.
fn tell(state: &crate::AppState) {
    crate::announce_queue_state(state);
}

/// Extract that a Rust slot pool has no `refresh()` (see the module note).
///
/// Processes-wide monotonic clock (`time.monotonic`).
fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// `datetime.now(timezone.utc).isoformat(timespec='seconds')`.
fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// The process-wide switch (`focus`), created on first use.
static FOCUS: Mutex<Option<Arc<Focus>>> = Mutex::new(None);

/// The one switch of this process (`focus`).
pub fn focus() -> Arc<Focus> {
    let mut slot = FOCUS.lock().unwrap_or_else(PoisonError::into_inner);
    slot.get_or_insert_with(|| Arc::new(Focus::new())).clone()
}

/// Set (or clear) the process-wide switch (`focus = Focus()`).
pub fn set_focus(focus: Option<Arc<Focus>>) {
    *FOCUS.lock().unwrap_or_else(PoisonError::into_inner) = focus;
}

#[cfg(test)]
mod tests {
    //! Mirrors `tests/test_maintenance_focus.py`.
    //!
    //! The Python tests reach several modules that are not ported yet
    //! (`web/routes/queue.py`, `web/routes/maintenance.py`,
    //! `web/routes/doctor.py`, `services/usage.py`, `downloads/disk_guard.py`),
    //! so the ones here cover the switch itself and the coordinator hand-off;
    //! the pause owners' own behaviour lives in `downloads_service` and
    //! `downtify-sources`. `_tick_held`'s slow-write races and the
    //! notification-log test need a thread-holding store and a log sink that
    //! have no counterpart here yet.

    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use downtify_core::env::Paths;
    use downtify_db::store::QueueStore;
    use downtify_db::{DatabaseSettings, Db};

    use super::*;

    /// The `(event, title, text)` triples a test's emit closure collected.
    type Sent = Arc<Mutex<Vec<(String, String, String)>>>;

    /// A unique temporary directory under the system temp dir (no `tempfile`
    /// crate in the workspace, like `memory_guard.rs`).
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("downtify-focus-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Drive an async future on a private runtime (avoids
    /// `clippy::await_holding_lock`).
    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// An `AppState` over a fresh temp volume pair, every schema created.
    async fn build_state(tag: &str) -> crate::AppState {
        let dir = temp_dir(tag);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir,
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let state = crate::AppState::new(paths, db);
        state.stores.ensure_schemas().await.unwrap();
        state
    }

    /// The saved rows, with writes that can be made to fail (`Store`).
    struct Store {
        real: QueueStore,
        fail_focus: Arc<AtomicBool>,
        fail_pause: Arc<AtomicBool>,
        writes: Arc<Mutex<Vec<(String, String)>>>,
        on_state_write: Arc<Mutex<Option<Run>>>,
        on_pause_write: Arc<Mutex<Option<Run>>>,
    }

    /// A hook the tests run inside a write (`monkeypatch` of `set_state_value`).
    type Run = Arc<dyn Fn() + Send + Sync>;

    impl Store {
        fn new(real: QueueStore) -> Self {
            Store {
                real,
                fail_focus: Arc::new(AtomicBool::new(false)),
                fail_pause: Arc::new(AtomicBool::new(false)),
                writes: Arc::new(Mutex::new(Vec::new())),
                on_state_write: Arc::new(Mutex::new(None)),
                on_pause_write: Arc::new(Mutex::new(None)),
            }
        }

        /// The saved Focus row (`row`).
        async fn row(&self) -> Value {
            serde_json::from_str(
                &self
                    .real
                    .state_value(KEY)
                    .await
                    .unwrap()
                    .unwrap_or_else(|| "{}".to_string()),
            )
            .unwrap()
        }

        /// The saved pause switch (`paused`).
        async fn paused(&self) -> bool {
            self.real.paused().await.unwrap()
        }

        fn set_fail_focus(&self, value: bool) {
            self.fail_focus.store(value, Ordering::SeqCst);
        }

        fn set_fail_pause(&self, value: bool) {
            self.fail_pause.store(value, Ordering::SeqCst);
        }

        fn writes(&self) -> Vec<(String, String)> {
            self.writes.lock().unwrap().clone()
        }

        fn clear_writes(&self) {
            self.writes.lock().unwrap().clear();
        }

        fn on_state(&self, run: Option<Run>) {
            *self.on_state_write.lock().unwrap() = run;
        }

        fn run_state_hook(&self) {
            let hook = self.on_state_write.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }

        fn run_pause_hook(&self) {
            let hook = self.on_pause_write.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    impl FocusStore for Store {
        fn state_value<'a>(
            &'a self,
            key: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>> {
            Box::pin(async move {
                self.real
                    .state_value(key)
                    .await
                    .map_err(|err| err.to_string())
            })
        }

        fn set_state_value<'a>(
            &'a self,
            key: &'a str,
            value: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
            Box::pin(async move {
                if self.fail_focus.load(Ordering::SeqCst) {
                    return Err("disk".to_string());
                }
                self.writes
                    .lock()
                    .unwrap()
                    .push((key.to_string(), value.to_string()));
                self.real
                    .set_state_value(key, value)
                    .await
                    .map_err(|err| err.to_string())?;
                self.run_state_hook();
                Ok(())
            })
        }

        fn paused(&self) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
            Box::pin(async move { self.real.paused().await.map_err(|err| err.to_string()) })
        }

        fn set_paused(
            &self,
            value: bool,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            Box::pin(async move {
                if self.fail_pause.load(Ordering::SeqCst) {
                    return Err("disk".to_string());
                }
                self.writes.lock().unwrap().push((
                    "paused".to_string(),
                    if value { "1" } else { "0" }.to_string(),
                ));
                self.real
                    .set_paused(value)
                    .await
                    .map_err(|err| err.to_string())?;
                self.run_pause_hook();
                Ok(())
            })
        }
    }

    /// What Focus asks the coordinator, without jobs (`FakeCoordinator`).
    #[derive(Default)]
    struct FakeInner {
        paused: bool,
        waiting: bool,
        running: bool,
        paused_title: Option<String>,
        ended: Vec<String>,
        touched: usize,
        pause_changes: u64,
    }

    struct FakeCoordinator {
        inner: Mutex<FakeInner>,
    }

    impl FakeCoordinator {
        fn new() -> Self {
            FakeCoordinator {
                inner: Mutex::new(FakeInner::default()),
            }
        }

        fn set_running(&self, value: bool) {
            self.inner.lock().unwrap().running = value;
        }

        fn set_waiting(&self, value: bool) {
            self.inner.lock().unwrap().waiting = value;
        }

        fn set_paused_title(&self, title: Option<&str>) {
            self.inner.lock().unwrap().paused_title = title.map(str::to_string);
        }

        /// The tests' direct `rig.coord.paused = …` (no `pause_changes`).
        fn set_paused_direct(&self, value: bool) {
            self.inner.lock().unwrap().paused = value;
        }

        /// `finish`: the running job ends with `states`.
        fn finish(&self, states: &[&str]) {
            let mut inner = self.inner.lock().unwrap();
            inner.running = false;
            inner.ended.extend(states.iter().map(|s| (*s).to_string()));
        }

        fn touched(&self) -> usize {
            self.inner.lock().unwrap().touched
        }

        fn is_paused(&self) -> bool {
            self.inner.lock().unwrap().paused
        }
    }

    impl Line for FakeCoordinator {
        fn idle(&self) -> bool {
            let inner = self.inner.lock().unwrap();
            !inner.waiting && !inner.running
        }
        fn working(&self) -> bool {
            self.inner.lock().unwrap().running
        }
        fn paused_job(&self) -> Option<String> {
            let inner = self.inner.lock().unwrap();
            if inner.running {
                inner.paused_title.clone()
            } else {
                None
            }
        }
        fn take_ended(&self) -> Vec<String> {
            std::mem::take(&mut self.inner.lock().unwrap().ended)
        }
        fn touch(&self) {
            self.inner.lock().unwrap().touched += 1;
        }
        fn set_paused(&self, paused: bool) {
            let mut inner = self.inner.lock().unwrap();
            inner.paused = paused;
            inner.pause_changes += 1;
        }
        fn paused(&self) -> bool {
            self.inner.lock().unwrap().paused
        }
        fn pause_changes(&self) -> u64 {
            self.inner.lock().unwrap().pause_changes
        }
    }

    /// Focus as a (re)started Downtify has it (`Rig`).
    struct Rig {
        state: crate::AppState,
        store: Arc<Store>,
        fake: Arc<FakeCoordinator>,
        sent: Sent,
        now: Arc<Mutex<f64>>,
        focus: Arc<Focus>,
    }

    fn build_focus(now: &Arc<Mutex<f64>>, sent: &Sent) -> Arc<Focus> {
        let now = Arc::clone(now);
        let sent = Arc::clone(sent);
        Arc::new(
            Focus::with_clock(Arc::new(move || *now.lock().unwrap())).with_emit(Arc::new(
                move |event: &str, title: &str, text: &str| {
                    sent.lock().unwrap().push((
                        event.to_string(),
                        title.to_string(),
                        text.to_string(),
                    ));
                },
            )),
        )
    }

    impl Rig {
        async fn new(tag: &str) -> Rig {
            let state = build_state(tag).await;
            let store = Arc::new(Store::new(state.stores.queue.clone()));
            let now = Arc::new(Mutex::new(1000.0));
            let sent = Arc::new(Mutex::new(Vec::new()));
            let fake = Arc::new(FakeCoordinator::new());
            let focus = build_focus(&now, &sent);
            focus.restore(&state, &*store).await;
            Rig {
                state,
                store,
                fake,
                sent,
                now,
                focus,
            }
        }

        /// `restart`: Focus as a fresh process would restore it.
        async fn restart(&mut self) {
            self.state.queue_pause.focus_off();
            self.state.queue_pause.resume(0);
            if self.store.paused().await {
                self.state.queue_pause.pause();
            }
            self.focus = build_focus(&self.now, &self.sent);
            self.focus.restore(&self.state, &*self.store).await;
        }

        /// `at`: one tick `seconds` after the last.
        async fn at(&self, seconds: f64) {
            *self.now.lock().unwrap() += seconds;
            self.focus
                .tick(&self.state, &*self.store, &*self.fake)
                .await;
        }

        /// `run_one_job`.
        async fn run_one_job(&self) {
            self.fake.set_running(true);
            self.at(3.0).await;
            self.fake.finish(&["done"]);
            self.at(3.0).await;
        }

        /// The Python tests' `download_service.set_queue_paused(True)`: the
        /// user pauses and it saves at once.
        async fn user_pauses(&self) {
            self.state.queue_pause.pause();
            downloads_service::save_pause(&self.state, &*self.store).await;
        }

        /// The Python `queue_routes.pause_queue()` seam.
        async fn pause_queue(&self) {
            downloads_service::admin_took_over(&self.state);
            self.focus.keep_paused_after();
            self.state.queue_pause.pause();
            downloads_service::save_pause(&self.state, &*self.store).await;
        }

        /// The Python `queue_routes.resume_queue()` seam.
        async fn resume_queue(&self) {
            downloads_service::admin_took_over(&self.state);
            self.focus.resume_downloads(&self.state);
            self.focus
                .turn_off(&self.state, &*self.store, "downloads_resumed")
                .await;
            downloads_service::save_pause(&self.state, &*self.store).await;
        }

        fn sent(&self) -> Vec<(String, String, String)> {
            self.sent.lock().unwrap().clone()
        }

        fn view(&self) -> Value {
            self.focus.view(&self.state)
        }

        async fn turn_on(&self) -> Result<Value, NotSaved> {
            self.focus
                .turn_on(&self.state, &*self.store, Some(&*self.fake))
                .await
        }

        async fn turn_off(&self, reason: &str) -> Value {
            self.focus.turn_off(&self.state, &*self.store, reason).await
        }
    }

    // -- On and off ---------------------------------------------------------

    #[test]
    fn on_holds_downloads_and_is_saved() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("on").await;
            let view = rig.turn_on().await.unwrap();
            assert_eq!(view, rig.view());
            let mut view = view;
            let since = view.as_object_mut().unwrap().remove("since");
            assert!(
                since
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
            );
            assert_eq!(
                view,
                json!({
                    "on": true,
                    "done": 0,
                    "failed": 0,
                    "waiting_for_job": true,
                    "downloads_stay_paused": false,
                })
            );
            assert!(rig.state.queue_pause.focused());
            assert!(!rig.state.queue_pause.paused());
            assert_eq!(rig.store.row().await["on"], json!(true));
            assert_eq!(
                rig.sent(),
                vec![(
                    "maintenance".to_string(),
                    "Focus mode is on".to_string(),
                    "Normal downloads and watch checks wait until the queue is empty.".to_string(),
                )]
            );

            // A second press changes nothing.
            let since = rig.view()["since"].clone();
            rig.turn_on().await.unwrap();
            assert_eq!(rig.view()["since"], since);
            assert_eq!(rig.sent().len(), 1);

            let view = rig.turn_off("admin").await;
            assert_eq!(
                view,
                json!({
                    "on": false,
                    "since": null,
                    "done": 0,
                    "failed": 0,
                    "waiting_for_job": false,
                    "downloads_stay_paused": false,
                })
            );
            assert!(!rig.state.queue_pause.blocked());
            assert_eq!(rig.store.row().await["on"], json!(false));
            assert_eq!(rig.sent().len(), 1); // nothing by hand
        });
    }

    #[test]
    fn failed_save_leaves_focus_off() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("failed-save").await;
            rig.store.set_fail_focus(true);
            rig.state.queue_pause.pause();
            assert!(rig.turn_on().await.is_err());
            assert_eq!(rig.view()["on"], json!(false));
            assert!(!rig.state.queue_pause.focused());
            assert!(rig.state.queue_pause.paused());
            assert!(rig.sent().is_empty());
        });
    }

    #[test]
    fn a_failed_second_save_does_not_leave_on_in_the_database() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("second-save").await;
            let pause = Arc::clone(&rig.state.queue_pause);
            let fail = Arc::clone(&rig.store.fail_focus);
            rig.store.on_state(Some(Arc::new(move || {
                pause.pause();
                fail.store(true, Ordering::SeqCst);
            })));
            assert!(rig.turn_on().await.is_err());
            assert_eq!(rig.store.row().await["on"], json!(true));

            rig.store.on_state(None);
            rig.store.set_fail_focus(false);
            rig.at(3.0).await;
            assert_eq!(rig.store.row().await["on"], json!(false));
        });
    }

    #[test]
    fn a_save_that_failed_at_the_end_is_tried_again() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("end-failed").await;
            rig.turn_on().await.unwrap();
            rig.store.set_fail_focus(true);
            rig.turn_off("admin").await;
            assert!(!rig.state.queue_pause.blocked());
            assert_eq!(rig.store.row().await["on"], json!(true));
            rig.store.set_fail_focus(false);
            rig.at(3.0).await;
            assert_eq!(rig.store.row().await["on"], json!(false));
        });
    }

    #[test]
    fn clicks_and_the_tick_never_cross() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("cross").await;
            rig.turn_on().await.unwrap();
            let (_, _, _, _) = tokio::join!(
                rig.turn_off("admin"),
                rig.turn_on(),
                rig.focus.tick(&rig.state, &*rig.store, &*rig.fake),
                rig.turn_off("admin"),
            );
            assert!(!rig.state.queue_pause.focused());
            assert_eq!(rig.store.row().await["on"], json!(false));
        });
    }

    // -- The end ------------------------------------------------------------

    #[test]
    fn empty_queue_waits_for_a_first_job() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("empty").await;
            rig.turn_on().await.unwrap();
            for _ in 0..60 {
                rig.at(60.0).await;
            }
            let view = rig.view();
            assert_eq!(view["on"], json!(true));
            assert_eq!(view["waiting_for_job"], json!(true));
        });
    }

    #[test]
    fn ends_by_itself_after_the_last_job() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("ends").await;
            rig.turn_on().await.unwrap();
            rig.run_one_job().await;
            assert_eq!(rig.view()["waiting_for_job"], json!(false));
            rig.at(14.0).await;
            assert_eq!(rig.view()["on"], json!(true));
            rig.at(1.0).await;
            assert_eq!(rig.view()["on"], json!(false));
            assert!(!rig.state.queue_pause.blocked());
            assert_eq!(
                rig.sent().last().cloned(),
                Some((
                    "maintenance".to_string(),
                    "Focus finished: 1 job done".to_string(),
                    "Downloads have resumed.".to_string(),
                ))
            );
        });
    }

    #[test]
    fn the_title_counts_done_and_failed_apart() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("counts").await;
            rig.turn_on().await.unwrap();
            rig.fake
                .finish(&["done", "failed", "done", "stopped", "skipped"]);
            rig.at(3.0).await;
            assert_eq!(rig.view()["done"], json!(2));
            assert_eq!(rig.view()["failed"], json!(1));
            rig.at(15.0).await;
            assert_eq!(
                rig.sent().last().unwrap().1,
                "Focus finished: 2 jobs done, 1 failed"
            );
        });
    }

    #[test]
    fn the_title_with_no_job_done() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            for (ended, title) in [
                (vec!["stopped"], "Focus finished"),
                (vec!["skipped", "stopped"], "Focus finished"),
                (vec!["failed"], "Focus finished: 0 jobs done, 1 failed"),
            ] {
                let rig = Rig::new("title-none").await;
                rig.turn_on().await.unwrap();
                rig.fake.finish(&ended);
                rig.at(3.0).await;
                rig.at(15.0).await;
                assert_eq!(rig.sent().last().unwrap().1, title);
            }
        });
    }

    #[test]
    fn jobs_that_ended_before_focus_do_not_count() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("before").await;
            rig.fake.finish(&["done"]);
            rig.turn_on().await.unwrap();
            rig.at(3.0).await;
            assert_eq!(rig.view()["done"], json!(0));
            assert_eq!(rig.view()["waiting_for_job"], json!(true));
        });
    }

    #[test]
    fn a_follow_up_job_keeps_focus_on() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("follow-up").await;
            rig.turn_on().await.unwrap();
            rig.run_one_job().await;
            rig.at(10.0).await;
            rig.fake.set_running(true);
            rig.at(3.0).await;
            rig.fake.finish(&["done"]);
            rig.at(3.0).await;
            rig.at(14.0).await;
            assert_eq!(rig.view()["on"], json!(true));
            rig.at(1.0).await;
            assert_eq!(rig.view()["on"], json!(false));
            assert_eq!(rig.sent().last().unwrap().1, "Focus finished: 2 jobs done");
        });
    }

    #[test]
    fn memory_hold_keeps_focus_on() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("hold").await;
            rig.turn_on().await.unwrap();
            rig.run_one_job().await;
            rig.fake.set_waiting(true);
            for _ in 0..60 {
                rig.at(60.0).await;
            }
            assert_eq!(rig.view()["on"], json!(true));
        });
    }

    #[test]
    fn focus_keeps_the_readings_fresh() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("fresh").await;
            rig.at(3.0).await;
            assert_eq!(rig.fake.touched(), 0);
            rig.turn_on().await.unwrap();
            rig.at(3.0).await;
            assert_eq!(rig.fake.touched(), 1);
        });
    }

    #[test]
    fn job_left_paused_ends_focus() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("job-paused").await;
            rig.turn_on().await.unwrap();
            rig.fake.set_running(true);
            rig.at(3.0).await;
            // While downloads are paused too, the job waits for the user.
            rig.state.queue_pause.pause();
            rig.fake.set_paused_title(Some("Library upgrade"));
            for _ in 0..20 {
                rig.at(60.0).await;
            }
            assert_eq!(rig.view()["on"], json!(true));
            rig.state.queue_pause.resume(0);
            rig.at(3.0).await;
            rig.at(599.0).await;
            assert_eq!(rig.view()["on"], json!(true));
            rig.at(1.0).await;
            assert_eq!(rig.view()["on"], json!(false));
            assert!(!rig.state.queue_pause.blocked());
            assert_eq!(
                rig.sent().last().cloned(),
                Some((
                    "maintenance".to_string(),
                    "Focus mode turned off".to_string(),
                    "Library upgrade has been paused for 10 minutes, so downloads have resumed."
                        .to_string(),
                ))
            );
        });
    }

    #[test]
    fn job_resumed_in_time_starts_the_count_over() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("resumed-time").await;
            rig.turn_on().await.unwrap();
            rig.fake.set_running(true);
            rig.fake.set_paused_title(Some("Library upgrade"));
            rig.at(3.0).await;
            rig.at(500.0).await;
            rig.fake.set_paused_title(None);
            rig.at(3.0).await;
            rig.fake.set_paused_title(Some("Library upgrade"));
            rig.at(3.0).await;
            rig.at(500.0).await;
            assert_eq!(rig.view()["on"], json!(true));
        });
    }

    #[test]
    fn job_left_paused_never_says_resumed_when_it_is_not() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("never-resumed").await;
            rig.state.queue_pause.pause();
            rig.turn_on().await.unwrap();
            rig.fake.set_running(true);
            rig.fake.set_paused_title(Some("Library upgrade"));
            rig.at(3.0).await;
            rig.at(600.0).await;
            assert!(rig.state.queue_pause.paused());
            assert_eq!(
                rig.sent().last().unwrap().2,
                "Library upgrade has been paused for 10 minutes. Downloads stay paused, as they were."
            );
        });
    }

    // -- The job queue's own pause ------------------------------------------

    #[test]
    fn turning_focus_on_resumes_the_job_queue() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("resumes-line").await;
            rig.fake.set_paused_direct(true);
            rig.turn_on().await.unwrap();
            assert!(!rig.fake.is_paused());
        });
    }

    #[test]
    fn a_job_queue_paused_before_a_crash_ends_focus() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let mut rig = Rig::new("crash").await;
            rig.turn_on().await.unwrap();
            rig.fake.set_paused_direct(true);
            rig.restart().await;
            rig.at(3.0).await;
            assert_eq!(rig.view()["on"], json!(false));
            assert!(!rig.state.queue_pause.blocked());
        });
    }

    #[test]
    fn focus_resumes_only_a_pause_from_before_its_click() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("clicks-line").await;
            rig.fake.set_paused(true);
            let line = Arc::clone(&rig.fake);
            rig.store.on_state(Some(Arc::new(move || {
                line.set_paused(false);
                line.set_paused(true);
            })));
            rig.turn_on().await.unwrap();
            assert!(rig.fake.is_paused());
        });
    }

    // -- A pause of the user's ----------------------------------------------

    #[test]
    fn user_pause_before_focus_comes_back() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("user-pause").await;
            rig.user_pauses().await;
            rig.turn_on().await.unwrap();
            assert!(!rig.state.queue_pause.paused());
            assert!(rig.state.queue_pause.blocked());
            assert_eq!(rig.view()["downloads_stay_paused"], json!(true));
            rig.run_one_job().await;
            rig.at(15.0).await;
            assert_eq!(rig.view()["on"], json!(false));
            assert!(rig.state.queue_pause.paused());
            assert!(rig.store.paused().await);
            assert_eq!(rig.store.row().await["restore_pause"], json!(false));
            assert_eq!(rig.sent().last().unwrap().2, STAYS);
        });
    }

    #[test]
    fn user_pause_during_focus_stays() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("during").await;
            rig.turn_on().await.unwrap();
            rig.pause_queue().await;
            let status = rig.state.queue_pause.status();
            assert!(status.paused);
            assert!(status.focus);
            assert_eq!(rig.view()["on"], json!(true));
            assert!(rig.state.queue_pause.paused());
            assert_eq!(rig.view()["downloads_stay_paused"], json!(true));
            rig.run_one_job().await;
            assert_eq!(rig.store.row().await["restore_pause"], json!(true));
            rig.at(15.0).await;
            assert_eq!(rig.view()["on"], json!(false));
            assert!(rig.state.queue_pause.paused());
        });
    }

    #[test]
    fn user_resume_during_focus_ends_it() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("user-resume").await;
            rig.user_pauses().await;
            rig.turn_on().await.unwrap();
            rig.pause_queue().await;
            rig.resume_queue().await;
            let status = rig.state.queue_pause.status();
            assert!(!status.paused);
            assert!(!status.focus);
            assert_eq!(rig.view()["on"], json!(false));
            assert!(!rig.state.queue_pause.blocked());
            assert!(!rig.store.paused().await);
            assert_eq!(rig.store.row().await["restore_pause"], json!(false));
        });
    }

    // -- Restarts -----------------------------------------------------------

    #[test]
    fn restart_keeps_focus_and_its_counts() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let mut rig = Rig::new("restart").await;
            rig.user_pauses().await;
            rig.turn_on().await.unwrap();
            rig.run_one_job().await;
            rig.fake.set_running(true);
            rig.at(3.0).await;
            let before = rig.view();
            let sent = rig.sent();

            rig.restart().await;
            assert_eq!(rig.view(), before);
            assert_eq!(before["done"], json!(1));
            assert_eq!(before["downloads_stay_paused"], json!(true));
            assert!(rig.state.queue_pause.focused());
            assert!(!rig.state.queue_pause.paused());
            assert_eq!(rig.sent(), sent);
            rig.fake.finish(&["done"]);
            rig.at(3.0).await;
            rig.at(15.0).await;
            assert!(rig.state.queue_pause.paused());
            assert_eq!(rig.sent().last().unwrap().1, "Focus finished: 2 jobs done");
        });
    }

    #[test]
    fn unreadable_state_means_off() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            for value in ["", "x", "[]", "{\"on\": \"yes\"}", "{\"on\": false}"] {
                let mut rig = Rig::new("unreadable").await;
                rig.store.real.set_state_value(KEY, value).await.unwrap();
                rig.restart().await;
                assert_eq!(rig.view()["on"], json!(false));
                assert!(!rig.state.queue_pause.blocked());
            }
        });
    }

    #[test]
    fn odd_counts_are_read_as_none() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let mut rig = Rig::new("odd-counts").await;
            rig.store
                .real
                .set_state_value(
                    KEY,
                    "{\"on\": true, \"done\": \"x\", \"failed\": null, \"since\": 4}",
                )
                .await
                .unwrap();
            rig.restart().await;
            let view = rig.view();
            assert_eq!(view["on"], json!(true));
            assert_eq!(view["done"], json!(0));
            assert_eq!(view["failed"], json!(0));
            assert_eq!(view["since"], json!(null));
        });
    }

    #[test]
    fn the_row_is_saved_before_the_pause_is_taken_over() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let rig = Rig::new("row-first").await;
            rig.user_pauses().await;
            rig.store.clear_writes();
            rig.turn_on().await.unwrap();
            let writes = rig.store.writes();
            assert_eq!(writes[0].0, KEY);
            let row: Value = serde_json::from_str(&writes[0].1).unwrap();
            assert_eq!(row["restore_pause"], json!(true));
            assert_eq!(writes[1], ("paused".to_string(), "0".to_string()));

            rig.store.clear_writes();
            rig.turn_off("admin").await;
            let writes = rig.store.writes();
            assert_eq!(writes[0], ("paused".to_string(), "1".to_string()));
            assert_eq!(writes.last().unwrap().0, KEY);
        });
    }

    #[test]
    fn user_pause_whose_save_failed_comes_back_after_a_restart() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let mut rig = Rig::new("unsaved-pause").await;
            rig.user_pauses().await;
            rig.turn_on().await.unwrap();
            rig.store.set_fail_pause(true);
            rig.turn_off("admin").await;
            assert!(rig.state.queue_pause.paused());
            assert!(!rig.store.paused().await);
            assert_eq!(rig.store.row().await["on"], json!(false));
            assert_eq!(rig.store.row().await["restore_pause"], json!(true));

            rig.restart().await;
            assert!(rig.state.queue_pause.paused());
            assert!(!rig.state.queue_pause.focused());
            rig.store.set_fail_pause(false);
            rig.at(3.0).await;
            assert!(rig.store.paused().await);
            assert_eq!(rig.store.row().await["restore_pause"], json!(false));
        });
    }

    #[test]
    fn resume_forgets_a_pause_that_was_not_saved() {
        let _lock = crate::maintenance::memory_guard::test_lock();
        block_on(async {
            let mut rig = Rig::new("forget").await;
            rig.user_pauses().await;
            rig.turn_on().await.unwrap();
            rig.store.set_fail_pause(true);
            rig.turn_off("admin").await;
            rig.resume_queue().await;
            assert_eq!(rig.store.row().await["restore_pause"], json!(false));
            rig.restart().await;
            assert!(!rig.state.queue_pause.blocked());
        });
    }
}
