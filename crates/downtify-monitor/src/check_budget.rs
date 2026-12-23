//! The time one scheduled check may spend starting downloads (`OPS-08`,
//! `RULE-25`).
//!
//! The monitor sweep checks watches one at a time, so a big backfill or a slow
//! source would otherwise hold up every other watch for hours. [`CheckBudget`]
//! caps how long one check spends starting downloads at
//! [`WATCH_CHECK_BUDGET_SECONDS`] (30 minutes); when it runs out, the watch
//! stays due and carries on at the next sweep, after the others had their turn.
//!
//! The clock is restarted by [`CheckBudget::start`] when the check actually
//! begins: the time it spent waiting for its turn is not the check's own. Once
//! spent, a budget stays spent ([`CheckBudget::spent`] latches), so a check that
//! overran never counts as a normal one.
//!
//! A running check's budget lives in a task-local, like the Python `ContextVar`
//! it ports; a check someone started by hand runs with none, on its own beside
//! the scheduler. [`checked_now`] is the `last_checked` a check writes at its
//! end — left out when the check ran out of time, so the watch is still due.
//!
//! The budget is shared (`Arc`) so the sweep keeps a handle to it: after the
//! check returns it reads `ran_out` to say the watch used its whole turn, and
//! the check itself calls [`start_budget`] once it begins, so the time it spent
//! waiting for its turn is not counted.
//!
//! This ports `CheckBudget`, `_budget_spent` and `_checked_now` from
//! `downtify/monitor/core.py`.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

/// The time one scheduled check may spend starting downloads.
#[derive(Debug)]
pub struct CheckBudget {
    seconds: f64,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    deadline: Instant,
    ran_out: bool,
}

fn deadline_in(seconds: f64) -> Instant {
    Instant::now() + Duration::from_secs_f64(seconds)
}

impl CheckBudget {
    /// A budget of *seconds*, its clock already running.
    ///
    /// A negative value is treated as none. The sweep builds it with
    /// [`WATCH_CHECK_BUDGET_SECONDS`].
    pub fn new(seconds: f64) -> Self {
        let seconds = seconds.max(0.0);
        CheckBudget {
            seconds,
            state: Mutex::new(State {
                deadline: deadline_in(seconds),
                ran_out: false,
            }),
        }
    }

    /// Start the clock now: time spent waiting for a turn isn't the check's.
    pub fn start(&self) {
        self.state.lock().expect("check budget lock").deadline = deadline_in(self.seconds);
    }

    /// Whether the check has run out of time. Once it has, it stays so.
    pub fn spent(&self) -> bool {
        let mut state = self.state.lock().expect("check budget lock");
        if !state.ran_out && Instant::now() >= state.deadline {
            state.ran_out = true;
        }
        state.ran_out
    }

    /// Whether the budget has run out, reading the latch rather than the clock.
    pub fn ran_out(&self) -> bool {
        self.state.lock().expect("check budget lock").ran_out
    }
}

tokio::task_local! {
    /// The running scheduled check's budget; unset for a check someone started
    /// (it runs on its own, beside the scheduler). A `ContextVar` in Python.
    static CHECK_BUDGET: Arc<CheckBudget>;
}

/// Within *future*, the running scheduled check's budget is *budget*.
///
/// The caller keeps its own handle to the same budget to read `ran_out` once
/// the check returns.
pub async fn with_budget<F: Future>(budget: Arc<CheckBudget>, future: F) -> F::Output {
    CHECK_BUDGET.scope(budget, future).await
}

/// Restart the running check's clock: the time it spent waiting for its turn is
/// not the check's own (the Python `budget.start()` at the top of a check).
/// Does nothing with no budget set.
pub fn start_budget() {
    let _ = CHECK_BUDGET.try_with(|budget| budget.start());
}

/// Whether the running scheduled check has run out of time. `false` with no
/// budget set (a check someone started by hand).
pub fn budget_spent() -> bool {
    CHECK_BUDGET
        .try_with(|budget| budget.spent())
        .unwrap_or(false)
}

/// `last_checked` for the end of a check: left out when the check ran out of
/// time, so the watch is still due and carries on at the next sweep.
pub fn checked_now() -> Map<String, Value> {
    let mut out = Map::new();
    if CHECK_BUDGET
        .try_with(|budget| budget.ran_out())
        .unwrap_or(false)
    {
        return out;
    }
    out.insert(
        "last_checked".into(),
        Value::String(downtify_db::time::now_iso()),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_budget_has_time_left() {
        let budget = CheckBudget::new(60.0);
        assert!(!budget.spent());
        assert!(!budget.ran_out());
    }

    #[test]
    fn a_budget_runs_out_once_its_time_passes_and_stays_out() {
        let budget = CheckBudget::new(0.05);
        std::thread::sleep(Duration::from_millis(120));
        assert!(budget.spent());
        assert!(budget.ran_out());
        // It never gains time back on its own.
        assert!(budget.spent());
    }

    #[test]
    fn starting_the_clock_gives_a_check_its_whole_budget() {
        let budget = CheckBudget::new(0.05);
        // Long enough to have run out, but only waiting for a turn.
        std::thread::sleep(Duration::from_millis(120));
        budget.start();
        assert!(!budget.spent());
    }

    #[test]
    fn a_budget_of_no_time_is_already_spent() {
        let budget = CheckBudget::new(0.0);
        assert!(budget.spent());
        // Restarting the clock does not clear a budget that ran out.
        budget.start();
        assert!(budget.spent());
    }

    #[tokio::test]
    async fn no_budget_means_nothing_has_run_out() {
        assert!(!budget_spent());
        assert!(checked_now().contains_key("last_checked"));
    }

    #[tokio::test]
    async fn a_check_with_time_left_records_its_last_check() {
        with_budget(Arc::new(CheckBudget::new(60.0)), async {
            assert!(!budget_spent());
            let row = checked_now();
            assert!(row.contains_key("last_checked"));
        })
        .await;
    }

    #[tokio::test]
    async fn a_check_that_ran_out_leaves_the_watch_due() {
        with_budget(Arc::new(CheckBudget::new(0.0)), async {
            assert!(budget_spent());
            assert!(checked_now().is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn starting_the_clock_from_within_a_check_restarts_it() {
        // Built just before the check, then left waiting past its whole
        // budget: restarting the clock gives the check its time back.
        let budget = Arc::new(CheckBudget::new(0.05));
        tokio::time::sleep(Duration::from_millis(120)).await;
        let handle = Arc::clone(&budget);
        with_budget(budget, async {
            start_budget();
            assert!(!budget_spent());
        })
        .await;
        assert!(!handle.ran_out());
    }
}
