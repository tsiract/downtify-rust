//! The three distinct holds on the download queue (`RULE-11`).
//!
//! Reproduces `downtify/downloads/queue.py`'s `QueuePause`. While the ordinary
//! pause is on no download starts — a waiting job stays where it is, holding its
//! slot if it has one — and the downloads already running finish normally. Focus
//! is a second hold beside the pause: only normal downloads wait for it, not the
//! maintenance ones. The memory guard is a third, separate switch: on
//! [`MemoryLevel::Hold`] nothing new starts (maintenance included); on
//! [`MemoryLevel::Careful`] no more than its cap of downloads run at once.
//! Neither shows as a pause.
//!
//! A user's Resume of a live queue also staggers the starts that follow
//! ([`QueuePause::wait_for_start`]).

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// The queue reads as running, pausing or paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueState {
    /// Nothing holds the queue.
    Running,
    /// Held, but downloads are still running.
    Pausing,
    /// Held and nothing is running.
    Paused,
}

impl QueueState {
    /// The wire name (`/api/ws` `queue_state`).
    pub fn as_str(self) -> &'static str {
        match self {
            QueueState::Running => "running",
            QueueState::Pausing => "pausing",
            QueueState::Paused => "paused",
        }
    }
}

/// The memory guard's level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryLevel {
    /// Nothing holds.
    Normal,
    /// At most a cap of downloads run at once.
    Careful,
    /// Nothing new starts.
    Hold,
}

impl MemoryLevel {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryLevel::Normal => "normal",
            MemoryLevel::Careful => "careful",
            MemoryLevel::Hold => "hold",
        }
    }

    /// Parse the coordinator's level, defaulting to [`MemoryLevel::Normal`].
    pub fn parse(text: &str) -> Self {
        match text {
            "careful" => MemoryLevel::Careful,
            "hold" => MemoryLevel::Hold,
            _ => MemoryLevel::Normal,
        }
    }
}

/// Downloads allowed at once while memory is `careful`
/// (`downtify/maintenance/memory_guard.py`).
pub fn careful_cap(slots: usize) -> usize {
    std::cmp::max(1, slots / 2)
}

/// The queue's switch state, as the `queue_state` event carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueStatus {
    /// Held for either reason.
    pub paused: bool,
    /// Focus is on.
    pub focus: bool,
    /// The queue state.
    pub state: QueueState,
    /// The running downloads counted for `state`.
    pub active: usize,
    /// The memory guard's level.
    pub memory: MemoryLevel,
}

/// Spread out the first wave of starts, even at the largest slot count.
const MIN_RAMP_SECONDS: f64 = 8.0;
/// Seconds between two starts while ramping.
const START_INTERVAL: f64 = 1.0;

/// A callback fired when the last running download of a paused queue ends, so
/// the API can broadcast the new state (`queue_pause.on_drained`).
pub type DrainedCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug)]
struct Inner {
    paused: bool,
    focused: bool,
    /// Seconds Focus was on, up to its last end.
    focus_total: f64,
    /// When the Focus that is on now began.
    focus_since: Option<Instant>,
    normal: usize,
    maintenance: usize,
    memory: MemoryLevel,
    memory_cap: usize,
    /// When the current ramp began, if one is running.
    resumed_at: Option<Instant>,
    /// The moment the ramp ends.
    ramp_until: Option<Instant>,
    /// The earliest moment the next start may go.
    next_start: Option<Instant>,
}

/// Hold new downloads while paused; count the ones still running
/// (`downtify/downloads/queue.py`'s `QueuePause`).
pub struct QueuePause {
    inner: Mutex<Inner>,
    notify: Notify,
    start_lock: tokio::sync::Mutex<()>,
    on_drained: Mutex<Option<DrainedCallback>>,
}

impl Default for QueuePause {
    fn default() -> Self {
        QueuePause::new()
    }
}

impl QueuePause {
    /// A fresh, running switch.
    pub fn new() -> Self {
        QueuePause {
            inner: Mutex::new(Inner {
                paused: false,
                focused: false,
                focus_total: 0.0,
                focus_since: None,
                normal: 0,
                maintenance: 0,
                memory: MemoryLevel::Normal,
                memory_cap: 0,
                resumed_at: None,
                ramp_until: None,
                next_start: None,
            }),
            notify: Notify::new(),
            start_lock: tokio::sync::Mutex::new(()),
            on_drained: Mutex::new(None),
        }
    }

    /// Set what is called when a paused queue drains.
    pub fn set_on_drained(&self, callback: Option<DrainedCallback>) {
        *self.on_drained.lock().expect("drained lock") = callback;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("queue pause lock")
    }

    /// The ordinary pause only; Focus doesn't count.
    pub fn paused(&self) -> bool {
        self.lock().paused
    }

    /// Focus is on.
    pub fn focused(&self) -> bool {
        self.lock().focused
    }

    /// How long Focus has been on since the app started, all its turns
    /// together.
    pub fn focus_seconds(&self) -> f64 {
        let inner = self.lock();
        inner.focus_total + focus_turn(&inner)
    }

    /// Every running download, normal and maintenance.
    pub fn running_total(&self) -> usize {
        let inner = self.lock();
        inner.normal + inner.maintenance
    }

    /// The memory guard's level.
    pub fn memory_level(&self) -> MemoryLevel {
        self.lock().memory
    }

    /// Whether normal downloads wait, for either reason.
    pub fn blocked(&self) -> bool {
        let inner = self.lock();
        inner.paused || inner.focused
    }

    /// Running downloads; while only Focus holds the queue, the maintenance
    /// ones are left out (it doesn't wait for them).
    pub fn active(&self) -> usize {
        let inner = self.lock();
        if inner.focused && !inner.paused {
            inner.normal
        } else {
            inner.normal + inner.maintenance
        }
    }

    /// The queue state.
    pub fn state(&self) -> QueueState {
        let inner = self.lock();
        if !(inner.paused || inner.focused) {
            return QueueState::Running;
        }
        let active = if inner.focused && !inner.paused {
            inner.normal
        } else {
            inner.normal + inner.maintenance
        };
        if active > 0 {
            QueueState::Pausing
        } else {
            QueueState::Paused
        }
    }

    /// The switch state, as the `queue_state` event carries it.
    pub fn status(&self) -> QueueStatus {
        let inner = self.lock();
        let blocked = inner.paused || inner.focused;
        let active = if inner.focused && !inner.paused {
            inner.normal
        } else {
            inner.normal + inner.maintenance
        };
        let state = if !blocked {
            QueueState::Running
        } else if active > 0 {
            QueueState::Pausing
        } else {
            QueueState::Paused
        };
        QueueStatus {
            paused: blocked,
            focus: inner.focused,
            state,
            active,
            memory: inner.memory,
        }
    }

    /// The memory guard's say: `normal`, `careful` (at most `cap` downloads
    /// running) or `hold` (nothing new starts). Running downloads are never
    /// stopped.
    pub fn set_memory(&self, level: MemoryLevel, cap: usize) {
        {
            let mut inner = self.lock();
            if (level, cap) == (inner.memory, inner.memory_cap) {
                return;
            }
            inner.memory = level;
            inner.memory_cap = cap;
        }
        self.notify.notify_waiters();
    }

    /// Turn the ordinary pause on.
    pub fn pause(&self) {
        self.lock().paused = true;
    }

    /// Lift the ordinary pause. With `slots` (a user's Resume of a paused queue)
    /// the next starts are staggered; without, it just restores the switch.
    pub fn resume(&self, slots: usize) {
        {
            let mut inner = self.lock();
            if slots > 0 && !inner.paused {
                return;
            }
            set_ramp(&mut inner, slots);
            inner.paused = false;
        }
        self.notify.notify_waiters();
    }

    /// Space out the starts that follow, as after a Resume (a restart picking a
    /// saved queue back up starts every slot at once otherwise).
    pub fn stagger(&self, slots: usize) {
        let mut inner = self.lock();
        set_ramp(&mut inner, slots);
    }

    /// Turn Focus on.
    pub fn focus_on(&self) {
        let mut inner = self.lock();
        if !inner.focused {
            inner.focus_since = Some(Instant::now());
        }
        inner.focused = true;
    }

    /// Turn Focus off.
    pub fn focus_off(&self) {
        {
            let mut inner = self.lock();
            inner.focus_total += focus_turn(&inner);
            inner.focused = false;
        }
        self.notify.notify_waiters();
    }

    /// Whether a job of this kind is held right now (lock held).
    fn held_locked(inner: &Inner, maintenance: bool) -> bool {
        inner.memory == MemoryLevel::Hold
            || if maintenance {
                inner.paused
            } else {
                inner.paused || inner.focused
            }
    }

    /// Whether the memory guard's cap is reached (lock held).
    fn over_cap(inner: &Inner) -> bool {
        inner.memory == MemoryLevel::Careful
            && inner.memory_cap > 0
            && inner.normal + inner.maintenance >= inner.memory_cap
    }

    /// Wait until nothing holds a job of this kind.
    async fn wait_while_held(&self, maintenance: bool) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !Self::held_locked(&self.lock(), maintenance) {
                return;
            }
            notified.await;
        }
    }

    /// Return once the queue runs — at once when nothing holds it. A
    /// `maintenance` download waits only for the ordinary pause. `after_resume`
    /// also waits for the head start given to the downloads after a user's
    /// Resume.
    pub async fn wait(&self, maintenance: bool, after_resume: f64) {
        loop {
            self.wait_while_held(maintenance).await;
            if after_resume <= 0.0 {
                return;
            }
            let Some(resumed_at) = self.lock().resumed_at else {
                return;
            };
            let target = resumed_at + Duration::from_secs_f64(after_resume);
            let now = Instant::now();
            if now >= target {
                return;
            }
            tokio::time::sleep(target - now).await;
            // May have paused or resumed again meanwhile.
        }
    }

    /// Wait only for Focus to end, whatever the ordinary pause says.
    pub async fn wait_focus(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.lock().focused {
                return;
            }
            notified.await;
        }
    }

    /// Space out starts after Resume, across all download slots.
    pub async fn wait_for_start(&self, maintenance: bool) {
        loop {
            // Wait out a pause (or Focus) before taking the gate: a held normal
            // download must not keep it from the maintenance downloads Focus
            // lets through.
            self.wait(maintenance, 0.0).await;
            // A fair lock keeps later rows from overtaking an earlier one and
            // leaves only one timer running, even with many free slots.
            let _gate = self.start_lock.lock().await;
            loop {
                if Self::held_locked(&self.lock(), maintenance) {
                    break; // Held again meanwhile: give the gate up while it waits.
                }
                let now = Instant::now();
                let (ramp_until, next_start) = {
                    let inner = self.lock();
                    (inner.ramp_until, inner.next_start)
                };
                match ramp_until {
                    Some(until) if now < until => match next_start {
                        Some(next) if now < next => {
                            tokio::time::sleep(next.saturating_duration_since(now)).await;
                        }
                        _ => {
                            self.lock().next_start =
                                Some(now + Duration::from_secs_f64(START_INTERVAL));
                            return;
                        }
                    },
                    _ => return,
                }
            }
        }
    }

    /// Wait until a download of this kind may start, then count it as running;
    /// the count drops when the returned future completes.
    pub async fn running<F: Future>(&self, maintenance: bool, work: F) -> F::Output {
        self.enter(maintenance).await;
        let out = {
            let _counter = Counter {
                pause: self,
                maintenance,
            };
            work.await
        };
        if self.drained(maintenance) {
            self.fire_drained().await;
        }
        out
    }

    /// Wait for a slot under the switches, then count one download as running.
    async fn enter(&self, maintenance: bool) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self.lock();
                if !Self::held_locked(&inner, maintenance) && !Self::over_cap(&inner) {
                    count(&mut inner, maintenance, 1);
                    return;
                }
            }
            notified.await;
        }
    }

    /// Whether a paused queue just drained (`running`'s `on_drained` check).
    fn drained(&self, maintenance: bool) -> bool {
        let inner = self.lock();
        let held = if maintenance {
            inner.paused
        } else {
            inner.paused || inner.focused
        };
        let active = inner.normal + inner.maintenance;
        held && active == 0
    }

    async fn fire_drained(&self) {
        let callback = self.on_drained.lock().expect("drained lock").clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    /// Drop one running download's count (`Counter`'s `Drop`).
    fn leave(&self, maintenance: bool) {
        let wake = {
            let mut inner = self.lock();
            count(&mut inner, maintenance, -1);
            // A place under the memory guard's cap came free.
            inner.memory == MemoryLevel::Careful
        };
        if wake {
            self.notify.notify_waiters();
        }
    }
}

/// Decrements the running count however the download ends, even on a panic.
struct Counter<'a> {
    pause: &'a QueuePause,
    maintenance: bool,
}

impl Drop for Counter<'_> {
    fn drop(&mut self) {
        self.pause.leave(self.maintenance);
    }
}

fn count(inner: &mut Inner, maintenance: bool, change: isize) {
    let slot = if maintenance {
        &mut inner.maintenance
    } else {
        &mut inner.normal
    };
    *slot = slot.saturating_add_signed(change);
}

fn focus_turn(inner: &Inner) -> f64 {
    if !inner.focused {
        return 0.0;
    }
    match inner.focus_since {
        Some(since) => since.elapsed().as_secs_f64(),
        None => 0.0,
    }
}

fn set_ramp(inner: &mut Inner, slots: usize) {
    if slots == 0 {
        inner.resumed_at = None;
        inner.ramp_until = None;
    } else {
        let now = Instant::now();
        inner.resumed_at = Some(now);
        let seconds = MIN_RAMP_SECONDS.max(slots as f64 * START_INTERVAL);
        inner.ramp_until = Some(now + Duration::from_secs_f64(seconds));
    }
    inner.next_start = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn pause_holds_a_normal_download_but_not_a_maintenance_one() {
        let pause = QueuePause::new();
        pause.pause();
        assert!(pause.paused());
        assert!(pause.blocked());
        // A maintenance download is not held by Focus, but it is by a pause.
        assert!(QueuePause::held_locked(&pause.lock(), true));

        // A normal download waits; the maintenance one goes through Focus.
        pause.resume(0);
        pause.focus_on();
        assert!(pause.blocked());
        assert!(pause.focused());
        assert!(!QueuePause::held_locked(&pause.lock(), true));
    }

    #[tokio::test]
    async fn wait_returns_immediately_when_nothing_holds() {
        let pause = QueuePause::new();
        pause.wait(false, 0.0).await;
        pause.wait(true, 0.0).await;
        assert_eq!(pause.state(), QueueState::Running);
    }

    #[tokio::test]
    async fn running_counts_and_drains_announce_once() {
        let pause = Arc::new(QueuePause::new());
        let announced = Arc::new(AtomicUsize::new(0));
        let seen = announced.clone();
        pause.set_on_drained(Some(Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        })));

        // A download starts running on a live queue (like `queue_turn` letting
        // it through before the pause): it counts itself at once.
        let work = {
            let pause = pause.clone();
            async move {
                pause
                    .running(false, async {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    })
                    .await;
            }
        };
        let handle = tokio::spawn(work);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(pause.state(), QueueState::Running);
        assert_eq!(pause.running_total(), 1);

        // A pause comes in while it runs: the queue reads as pausing.
        pause.pause();
        assert_eq!(pause.state(), QueueState::Pausing);
        handle.await.unwrap();
        // The download drained: paused, announced once.
        assert_eq!(pause.state(), QueueState::Paused);
        assert_eq!(announced.load(Ordering::SeqCst), 1);
        assert_eq!(pause.running_total(), 0);
    }

    #[tokio::test]
    async fn hold_lets_a_waiting_download_start_when_lifted() {
        let pause = Arc::new(QueuePause::new());
        pause.set_memory(MemoryLevel::Hold, 0);

        let started = Arc::new(AtomicUsize::new(0));
        let seen = started.clone();
        let pause_for_task = pause.clone();
        let handle = tokio::spawn(async move {
            pause_for_task
                .running(true, async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                })
                .await;
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(started.load(Ordering::SeqCst), 0);

        pause.set_memory(MemoryLevel::Normal, 0);
        handle.await.unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn careful_runs_at_most_the_cap() {
        let pause = Arc::new(QueuePause::new());
        pause.set_memory(MemoryLevel::Careful, 1);

        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let pause = pause.clone();
            let running = running.clone();
            let peak = peak.clone();
            handles.push(tokio::spawn(async move {
                pause
                    .running(false, async move {
                        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        running.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn careful_cap_is_half_the_slots_at_least_one() {
        assert_eq!(careful_cap(1), 1);
        assert_eq!(careful_cap(2), 1);
        assert_eq!(careful_cap(6), 3);
        assert_eq!(careful_cap(0), 1);
    }

    #[tokio::test]
    async fn stagger_spaces_out_the_first_starts() {
        let pause = QueuePause::new();
        pause.stagger(3);
        let began = Instant::now();
        // Sequential, like one worker picking jobs off the queue.
        for _ in 0..3 {
            pause.wait_for_start(false).await;
        }
        // Three starts: the first at once, then one per START_INTERVAL.
        assert!(began.elapsed() >= Duration::from_secs_f64(START_INTERVAL * 1.5));
    }

    #[tokio::test]
    async fn focus_time_adds_up_across_turns() {
        let pause = QueuePause::new();
        pause.focus_on();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let during = pause.focus_seconds();
        assert!(during >= 0.004);
        pause.focus_off();
        let first_turn = pause.focus_seconds();
        assert!(first_turn >= during);

        // A second turn adds to the total rather than resetting it.
        pause.focus_on();
        tokio::time::sleep(Duration::from_millis(5)).await;
        pause.focus_off();
        assert!(pause.focus_seconds() >= first_turn + 0.004);
    }
}
