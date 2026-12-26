//! How a start route takes its turn from the coordinator.
//!
//! A route that starts a heavy job hands its old start code to [`run`]. With
//! no coordinator (before startup, or in a test that never built one) the code
//! just runs, exactly as before. Otherwise the coordinator starts it now, or
//! keeps it in line and answers 202.
//!
//! Ports `downtify/maintenance/gate.py`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::coordinator::{self, RequestError};
use super::jobs::{self, Start, StartError};

/// Longest a request waits for a fresh reading before it uses the last
/// (`REFRESH_TIMEOUT`).
pub const REFRESH_TIMEOUT: f64 = 1.0;

/// The server's runtime, once a route has run on it. A start that needs the
/// runtime (it creates tasks) is sent back here when the coordinator's worker
/// thread starts it later (Python's module-level `_loop`).
static LOOP: Mutex<Option<tokio::runtime::Handle>> = Mutex::new(None);

/// `set_loop`: remember the runtime a route ran on, or clear it.
pub fn set_loop(handle: Option<tokio::runtime::Handle>) {
    *LOOP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = handle;
}

fn loop_handle() -> Option<tokio::runtime::Handle> {
    LOOP.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// What a start route answers: the start's own result when it starts at once,
/// else a "waiting" body the route turns into a 202.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The job started at once: the start's own answer (the route's JSON).
    Started(Value),
    /// The run is in the line: a 202 body ([`waiting_response`]).
    Waiting(Value),
}

/// `waiting_response`: the 202 body for a waiting run. The page says "Queued:
/// runs after <title>".
pub fn waiting_response(out: &Value) -> Value {
    json!({
        "waiting": true,
        "position": out.get("position").cloned().unwrap_or(Value::Null),
        "run_id": out.get("run_id").cloned().unwrap_or(Value::Null),
        "ahead_title": out.get("ahead_title").cloned().unwrap_or(Value::Null),
    })
}

/// `_on_loop`: wrap a start so that, when the coordinator's worker thread calls
/// it later, it runs on the server's runtime again. A start that creates tasks
/// cannot run outside a runtime; this is Rust's counterpart of Python sending
/// the coroutine back with `run_coroutine_threadsafe`.
fn on_loop_start(start: Start) -> Start {
    let start = Arc::new(Mutex::new(start));
    Box::new(move || {
        let start = start.clone();
        let into_inner = |cell: &Arc<Mutex<Start>>| {
            (cell
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner))()
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            return into_inner(&start);
        }
        match loop_handle() {
            None => into_inner(&start),
            Some(handle) => handle.block_on(async move { into_inner(&start) }),
        }
    })
}

/// `run`'s own result when it starts at once, else a 202 body.
///
/// `start`: when `None` it is made from the kind's registered `build` (by the
/// coordinator, only when the run starts).
///
/// `on_loop`: the start creates tasks on the runtime (Doctor, Low bitrate).
/// Otherwise it may block, so it runs in a worker thread. When `None` it comes
/// from the kind's spec.
///
/// `scheduled`: see [`coordinator::Coordinator::request`].
pub async fn run(
    kind: &str,
    start: Option<Start>,
    options: Option<Value>,
    on_loop: Option<bool>,
    scheduled: bool,
) -> Result<Answer, RequestError> {
    let spec = jobs::get(kind);
    let on_loop = on_loop.unwrap_or_else(|| spec.as_ref().is_none_or(|spec| spec.on_loop));
    let Some(coord) = coordinator::coordinator() else {
        let mut start = match start {
            Some(start) => start,
            None => {
                let Some(spec) = spec else {
                    return Err(RequestError::UnknownJob(format!(
                        "unknown heavy job: {kind}"
                    )));
                };
                build_start(&spec, options)?
            }
        };
        if on_loop {
            return Ok(Answer::Started(start()?));
        }
        return Ok(Answer::Started(off_loop(start).await?));
    };
    if on_loop {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            set_loop(Some(handle));
        }
        // The sources and the memory reader are read in a worker thread (and
        // for a second at most); the request then decides from that reading
        // and never calls them on the runtime.
        let refresh_coord = coord.clone();
        let refresh = tokio::task::spawn_blocking(move || refresh_coord.refresh(true));
        let _ = tokio::time::timeout(Duration::from_secs_f64(REFRESH_TIMEOUT), refresh).await;
        let start = start.map(on_loop_start);
        let out = coord.request(kind, start, options, true, scheduled)?;
        return Ok(finish(out));
    }
    // The whole request runs in a worker thread: the start may block.
    let owned_kind = kind.to_string();
    let out = tokio::task::spawn_blocking(move || {
        coord.request(&owned_kind, start, options, false, scheduled)
    })
    .await
    .map_err(|_| RequestError::UnknownJob("the start worker stopped".to_string()))??;
    Ok(finish(out))
}

/// `finish`: a waiting run becomes the 202 body, anything else its own result.
fn finish(out: Value) -> Answer {
    if out.get("state").and_then(Value::as_str) == Some("waiting") {
        return Answer::Waiting(waiting_response(&out));
    }
    Answer::Started(out.get("result").cloned().unwrap_or(Value::Null))
}

/// The start a kind's saved options make, mapped to a [`RequestError`] when
/// the build refuses (Python lets the `CannotRebuild` propagate).
fn build_start(spec: &jobs::JobSpec, options: Option<Value>) -> Result<Start, RequestError> {
    let options = options.unwrap_or_else(|| json!({}));
    (spec.build)(&options).map_err(|err| {
        RequestError::Start(StartError::Refused {
            text: err.message().to_string(),
            code: None,
        })
    })
}

/// Run a start off the runtime, in a worker thread (Python `asyncio.to_thread`).
/// Outside a runtime there is nothing to hand it back to, so it runs here.
async fn off_loop(mut start: Start) -> Result<Value, StartError> {
    if tokio::runtime::Handle::try_current().is_err() {
        return start();
    }
    tokio::task::spawn_blocking(start)
        .await
        // A start that panicked could not begin; keep it first in line.
        .unwrap_or(Err(StartError::NotReady))
}

/// `queue_scheduled`: put a run the timetable asks for at the end of the line.
///
/// Safe from any thread and never blocks on a source (it decides from the last
/// reading). Nothing happens without a coordinator, or when a run of that kind
/// already waits or runs. Errors are logged, not raised.
pub fn queue_scheduled(kind: &str, options: Option<Value>) {
    let Some(coord) = coordinator::coordinator() else {
        return;
    };
    if let Err(err) = coord.request(kind, None, options, true, true) {
        tracing::warn!("maintenance: could not queue scheduled {kind}: {err}");
    }
}

/// `queue_scheduled_or_start`: what a timetable calls when its run is due: the
/// run joins the end of the line ([`queue_scheduled`]), and `null` is returned.
///
/// Without a coordinator (a maintenance file that could not be loaded, or a
/// test that never built one) nothing would ever start it, so it starts at
/// once, as before the line existed, and its start's own answer is returned. A
/// kind whose start may block (`on_loop` false) is started in a worker thread
/// instead.
pub async fn queue_scheduled_or_start(
    kind: &str,
    options: Option<Value>,
) -> Result<Value, RequestError> {
    if coordinator::coordinator().is_none() {
        let Some(spec) = jobs::get(kind) else {
            return Err(RequestError::UnknownJob(format!(
                "unknown heavy job: {kind}"
            )));
        };
        let mut start = build_start(&spec, options)?;
        if spec.on_loop {
            return Ok(start()?);
        }
        return Ok(off_loop(start).await?);
    }
    queue_scheduled(kind, options);
    Ok(Value::Null)
}

#[cfg(test)]
pub(crate) fn test_lock() -> &'static Mutex<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    &LOCK
}
