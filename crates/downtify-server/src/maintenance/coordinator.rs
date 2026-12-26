//! Heavy library jobs take turns under a memory budget.
//!
//! The coordinator never runs a job itself. A caller asks for a turn with
//! [`Coordinator::request`]; the coordinator calls the caller's `start`
//! function when a slot is free, and otherwise keeps the run in a line.
//! [`Coordinator::tick`] (called every few seconds from a worker thread)
//! watches the running tasks and the memory, and starts the next waiting run
//! when it is safe.
//!
//! Running heavy jobs are found through the same task records the
//! notifications use, so a job started from its own page still counts.
//!
//! Ports `downtify/maintenance/coordinator.py`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use downtify_core::memory::{
    Level, MemoryLevel, MemoryReading, Source as MemorySource, budget_bytes, read_memory, slots,
    trim,
};

use super::jobs::{self, CannotRebuild, JobSpec, Start, StartError};
use crate::notifications::{Task, TaskList};

/// How many finished runs the history keeps (`HISTORY_MAX`).
pub const HISTORY_MAX: usize = 30;
/// A started run with no matching task after this long is recorded as done.
pub const GRACE_SECONDS: f64 = 30.0;
/// Progress samples older than this are dropped.
pub const SAMPLE_WINDOW: f64 = 600.0;
/// The two samples used for a speed must be at least this far apart.
pub const SAMPLE_MIN_SPAN: f64 = 60.0;
/// While nothing runs or waits and nobody looks at the page, the sources are
/// read only this often (the memory is read on every tick).
pub const IDLE_SOURCES_SECONDS: f64 = 30.0;
/// The page counts as watched this long after its last reading.
pub const WATCHED_SECONDS: f64 = 15.0;
/// Runs a restart stopped are announced this long after startup, once the
/// notifications are set up and jobs that resume by themselves (the Library
/// upgrade) have done so.
pub const INTERRUPTED_NOTICE_SECONDS: f64 = 60.0;
/// After a restart, the run that was running waits this long before it is
/// started again, so a job that resumes by itself (the Library upgrade) is
/// joined to its run instead of being started a second time.
pub const RESUME_GRACE_SECONDS: f64 = 30.0;
/// The notification event for what happens in the line of heavy jobs.
pub const EVENT: &str = "maintenance";

/// The settings file's name (`FILE_NAME`), for `configure`.
pub const FILE_NAME: &str = "maintenance.json";

/// The task sources: the tasks, and the task kinds whose source failed to
/// answer (`Callable[[], list[Task]]`, a `TaskList`).
pub type Sources = Arc<dyn Fn() -> TaskList + Send + Sync>;
/// The settings a job reads (`Callable[[], dict]`).
pub type Settings = Arc<dyn Fn() -> Value + Send + Sync>;
/// A memory reading (`Callable[[], MemoryReading]`).
pub type Read = Arc<dyn Fn() -> MemoryReading + Send + Sync>;
/// A monotonic clock in seconds (`time.monotonic`).
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
/// A notification sink (`notifications.emit`).
pub type Emit = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Why a [`Coordinator::request`] could not be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// No such heavy job is registered (Python's `ValueError`).
    UnknownJob(String),
    /// The start refused (Python re-raises the original exception).
    Start(StartError),
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestError::UnknownJob(kind) => write!(f, "{kind}"),
            RequestError::Start(StartError::NotReady) => write!(f, "not ready"),
            RequestError::Start(StartError::Refused { text, .. }) => write!(f, "{text}"),
        }
    }
}

impl std::error::Error for RequestError {}

impl From<StartError> for RequestError {
    fn from(err: StartError) -> Self {
        RequestError::Start(err)
    }
}

/// `refusal`: why a start failed, as plain text, and its code when it has
/// one.
pub fn refusal(err: &StartError) -> (String, Option<String>) {
    match err {
        StartError::NotReady => (String::new(), None),
        StartError::Refused { text, code } => (clip(text, 200), code.clone()),
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// The process-wide monotonic clock (`time.monotonic`).
fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn unknown_reading() -> MemoryReading {
    MemoryReading {
        used: None,
        limit: None,
        machine: None,
        source: MemorySource::Unknown,
    }
}

/// `_matches`: whether a task is a task of a kind.
fn matches(kind: &JobSpec, task: &Task) -> bool {
    task.kind == kind.task_kind
        && task.title.starts_with(&kind.task_title_prefix)
        && task.key.ends_with(&kind.task_key_suffix)
}

/// `_matching_kind`: the heavy kind a task belongs to, if any.
pub(crate) fn matching_kind(task: &Task) -> Option<JobSpec> {
    jobs::specs_view()
        .into_iter()
        .map(|(_name, spec)| spec)
        .find(|kind| matches(kind, task))
}

/// `_title`: the title of a heavy kind, or its name when unregistered.
fn title_of(kind: &str) -> String {
    jobs::get(kind)
        .map(|spec| spec.title)
        .unwrap_or_else(|| kind.to_string())
}

fn new_run_id() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..12)
        .map(|_| std::char::from_digit(rng.gen_range(0..16), 16).unwrap())
        .collect()
}

fn remove_by_id(runs: &mut Vec<Run>, run_id: &str) -> Option<Run> {
    let index = runs.iter().position(|run| run.run_id == run_id)?;
    Some(runs.remove(index))
}

/// One run in the line (`dict` in the Python original). Unknown keys loaded
/// from the saved file are kept in `extra` so a re-save does not drop them.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Run {
    run_id: String,
    kind: String,
    #[serde(default)]
    options: Value,
    #[serde(default = "waiting_state")]
    state: String,
    #[serde(default)]
    requested_at: String,
    #[serde(default)]
    seq: i64,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    finished_at: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hand_fix: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    resumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cause_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cause_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
    #[serde(flatten, default)]
    extra: Map<String, Value>,
}

fn waiting_state() -> String {
    "waiting".to_string()
}

/// `_valid_runs`: the entries of a saved list that can be used.
fn valid_runs(value: &Value) -> Vec<Run> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        if !object.get("run_id").is_some_and(Value::is_string)
            || !object.get("kind").is_some_and(Value::is_string)
        {
            continue;
        }
        let mut object = object.clone();
        if !object.get("options").is_some_and(Value::is_object) {
            object.insert("options".into(), Value::Object(Map::new()));
        }
        if let Ok(run) = serde_json::from_value::<Run>(Value::Object(object)) {
            runs.push(run);
        }
    }
    runs
}

/// Memory-only facts about a run that was started (`_Live`).
#[derive(Debug, Clone)]
struct Live {
    started_clock: f64,
    /// Tasks that were already running before this run started.
    ignore: HashSet<String>,
    /// Every task there was when this run started, and its state.
    seen: HashMap<String, String>,
    /// Its kind's source failed when it started.
    blind: bool,
    task_key: Option<String>,
}

struct Inner {
    path: Option<PathBuf>,
    level: MemoryLevel,
    running: Vec<Run>,
    waiting: Vec<Run>,
    interrupted: Vec<Run>,
    history: Vec<Run>,
    live: HashMap<String, Live>,
    starts: HashMap<String, Start>,
    samples: HashMap<String, Vec<(f64, i64)>>,
    progress: HashMap<String, (i64, i64)>,
    hold_notified: bool,
    paused: bool,
    pause_changes: u64,
    last_used: Option<i64>,
    last_budget: Option<i64>,
    tasks: TaskList,
    reading: Option<MemoryReading>,
    checked_at: Option<String>,
    sources_clock: Option<f64>,
    viewed_clock: Option<f64>,
    saw_heavy: bool,
    to_announce: Vec<String>,
    loaded: HashSet<String>,
    configured_clock: Option<f64>,
    seq: i64,
    notes: Vec<(String, String)>,
    drops: Vec<Run>,
    ended: Vec<String>,
}

/// The maintenance line (`Coordinator`).
pub struct Coordinator {
    sources: Sources,
    settings: Settings,
    read: Read,
    clock: Clock,
    emit: Emit,
    inner: Mutex<Inner>,
}

impl Coordinator {
    /// Build a coordinator. `sources` and `settings` are required; the rest
    /// have the Python defaults ([`read_memory`], [`monotonic`],
    /// [`crate::notifications::emit`]).
    pub fn new(sources: Sources, settings: Settings) -> Self {
        Self {
            sources,
            settings,
            read: Arc::new(|| read_memory(Path::new("/"))),
            clock: Arc::new(monotonic),
            emit: Arc::new(crate::notifications::emit),
            inner: Mutex::new(Inner::new(0.0)),
        }
    }

    pub fn with_read(mut self, read: Read) -> Self {
        self.read = read;
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_emit(mut self, emit: Emit) -> Self {
        self.emit = emit;
        self
    }

    pub fn with_sustain_seconds(self, sustain_seconds: f64) -> Self {
        *self.inner.lock().unwrap() = Inner::new(sustain_seconds);
        self
    }

    fn notify(&self, title: &str, text: &str) {
        // Never raises.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.emit)(EVENT, title, text);
        }));
    }

    /// `_send_notes`: send the notifications collected under the lock.
    fn send_notes(&self) {
        let notes = {
            let mut inner = self.inner.lock().unwrap();
            std::mem::take(&mut inner.notes)
        };
        for (title, text) in notes {
            self.notify(&title, &text);
        }
        self.send_drops();
    }

    /// `_send_drops`: call `on_drop` for the runs collected under the lock.
    fn send_drops(&self) {
        let drops = {
            let mut inner = self.inner.lock().unwrap();
            std::mem::take(&mut inner.drops)
        };
        for run in drops {
            let Some(spec) = jobs::get(&run.kind) else {
                continue;
            };
            let Some(on_drop) = &spec.on_drop else {
                continue;
            };
            let options = run.options.clone();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_drop(&options)));
        }
    }

    /// `touch`: the page was just served.
    pub fn touch(&self) {
        let now = (self.clock)();
        self.inner.lock().unwrap().viewed_clock = Some(now);
    }

    /// `configure`: load what a previous Downtify saved.
    pub fn configure(&self, path: Option<&Path>) {
        let mut inner = self.inner.lock().unwrap();
        inner.path = path.map(PathBuf::from);
        let Some(path) = inner.path.clone() else {
            return;
        };
        let data: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));

        let mut line: Vec<Run> = Vec::new();
        let mut stopped: Vec<Run> = Vec::new();
        for key in ["running", "waiting"] {
            for mut run in valid_runs(&data[key]) {
                if jobs::get(&run.kind).is_none() {
                    run.state = "interrupted".into();
                    stopped.push(run);
                    continue;
                }
                if key == "running" {
                    run.resumed = true;
                    run.started_at = None;
                }
                run.state = "waiting".into();
                line.push(run);
            }
        }
        let stopped_ids: Vec<String> = stopped.iter().map(|run| run.run_id.clone()).collect();
        inner.waiting = line;
        inner.loaded = inner.waiting.iter().map(|run| run.run_id.clone()).collect();
        inner.history = valid_runs(&data["history"]);
        inner.history.truncate(HISTORY_MAX);

        let mut seq = inner
            .waiting
            .iter()
            .chain(stopped.iter())
            .chain(inner.history.iter())
            .map(|run| run.seq)
            .max()
            .unwrap_or(0);
        for run in inner.waiting.iter_mut() {
            if run.seq == 0 {
                seq += 1;
                run.seq = seq;
            }
        }
        inner.seq = seq;

        // One interrupted run per kind (per slot): the newest wins.
        let mut old: Vec<((String, Value), Run)> = Vec::new();
        let existing = std::mem::take(&mut inner.interrupted);
        for run in stopped
            .into_iter()
            .chain(valid_runs(&data["interrupted"]))
            .chain(existing)
        {
            let slot = jobs::slot_of(&run.kind, Some(&run.options));
            let key = (run.kind.clone(), slot);
            if old.iter().any(|(existing, _)| *existing == key) {
                inner.drops.push(run);
            } else {
                old.push((key, run));
            }
        }
        inner.interrupted = old.into_iter().map(|(_key, run)| run).collect();
        inner.to_announce = stopped_ids;
        inner.configured_clock = Some((self.clock)());
        inner.paused = data.get("paused") == Some(&Value::Bool(true));
        inner.save();
    }

    /// `request`: ask for a turn for `kind`.
    pub fn request(
        &self,
        kind: &str,
        start: Option<Start>,
        options: Option<Value>,
        use_cache: bool,
        scheduled: bool,
    ) -> Result<Value, RequestError> {
        let spec = jobs::get(kind)
            .ok_or_else(|| RequestError::UnknownJob(format!("unknown heavy job: {kind}")))?;

        let (tasks, reading) = if use_cache {
            let inner = self.inner.lock().unwrap();
            let reading = inner.reading.unwrap_or_else(unknown_reading);
            (inner.tasks.clone(), reading)
        } else {
            ((self.sources)(), (self.read)())
        };

        let now = (self.clock)();
        let immediate;
        let run_id;
        let run_options;
        let title = spec.title.clone();
        // Our own copy of the start: only an actually waiting run hands it to
        // the coordinator to keep for its turn.
        let mut start = start;
        let mut answer: Option<Value> = None;

        {
            let mut inner = self.inner.lock().unwrap();
            if scheduled && let Some(run) = inner.running.iter().find(|run| run.kind == kind) {
                return Ok(json!({
                    "run_id": run.run_id,
                    "state": "running",
                    "position": Value::Null,
                    "result": Value::Null,
                }));
            }
            if (scheduled || spec.unique)
                && let Some(index) = inner.waiting.iter().position(|run| run.kind == kind)
            {
                let id = inner.waiting[index].run_id.clone();
                if !scheduled {
                    inner.join(&id, &spec, options.as_ref(), start.is_some());
                }
                return Ok(inner.waiting_answer(&id));
            }
            inner.clear_interrupted(kind, options.as_ref());
            inner.measure(&reading, &self.settings);
            let used = inner.last_used;
            let budget = inner.last_budget;
            let level = inner.level.update(used, budget, now);
            let run = Inner::new_run(&mut inner.seq, kind, options.clone());
            run_id = run.run_id.clone();
            run_options = run.options.clone();
            if !scheduled
                && !inner.paused
                && inner.waiting.is_empty()
                && inner.free_slot(&tasks.tasks, level)
            {
                inner.mark_started(run, &tasks, now);
                inner.save();
                immediate = true;
            } else {
                if spec.hand_fix && !scheduled {
                    let mut index = 0;
                    while index < inner.waiting.len() && inner.waiting[index].hand_fix {
                        index += 1;
                    }
                    inner.waiting.insert(index, run);
                } else {
                    inner.waiting.push(run);
                }
                if let Some(start) = start.take() {
                    inner.starts.insert(run_id.clone(), start);
                }
                inner.save();
                immediate = false;
                answer = Some(inner.waiting_answer(&run_id));
            }
        }

        self.send_drops();

        if !immediate {
            let answer = answer.unwrap_or(Value::Null);
            if !scheduled {
                let position = answer.get("position").cloned().unwrap_or(Value::Null);
                self.notify(
                    &format!("Waiting its turn: {title}"),
                    &format!(
                        "Number {position} in line. It starts by itself when other heavy jobs finish and memory allows."
                    ),
                );
            }
            return Ok(answer);
        }

        let built: Result<Start, CannotRebuild> = match start {
            Some(start) => Ok(start),
            None => Inner::build(kind, &run_options),
        };
        let mut start = match built {
            Ok(start) => start,
            Err(err) => {
                let mut inner = self.inner.lock().unwrap();
                if let Some(run) = remove_by_id(&mut inner.running, &run_id) {
                    inner.live.remove(&run_id);
                    inner.drops.push(run);
                }
                inner.save();
                drop(inner);
                self.send_drops();
                return Err(RequestError::Start(StartError::Refused {
                    text: err.message().to_string(),
                    code: None,
                }));
            }
        };
        match start() {
            Ok(value) => Ok(json!({
                "run_id": run_id,
                "state": "running",
                "position": Value::Null,
                "result": value,
            })),
            Err(StartError::NotReady) => {
                let mut inner = self.inner.lock().unwrap();
                inner.live.remove(&run_id);
                if let Some(mut run) = remove_by_id(&mut inner.running, &run_id) {
                    run.state = "waiting".into();
                    run.started_at = None;
                    inner.waiting.insert(0, run);
                }
                inner.starts.insert(run_id.clone(), start);
                inner.save();
                Ok(inner.waiting_answer(&run_id))
            }
            Err(err) => {
                let mut inner = self.inner.lock().unwrap();
                inner.live.remove(&run_id);
                if let Some(run) = remove_by_id(&mut inner.running, &run_id) {
                    inner.drops.push(run);
                }
                inner.save();
                drop(inner);
                self.send_drops();
                Err(RequestError::Start(err))
            }
        }
    }

    /// `remove`: take a waiting or interrupted run out of the line.
    pub fn remove(&self, run_id: &str) -> bool {
        let mut found = false;
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(index) = inner.waiting.iter().position(|run| run.run_id == run_id) {
                let run = inner.waiting.remove(index);
                inner.starts.remove(run_id);
                inner.drops.push(run);
                inner.save();
                found = true;
            } else if let Some(index) = inner
                .interrupted
                .iter()
                .position(|run| run.run_id == run_id)
            {
                let run = inner.interrupted.remove(index);
                inner.starts.remove(run_id);
                inner.drops.push(run);
                inner.save();
                found = true;
            }
        }
        self.send_drops();
        found
    }

    /// `move`: put a waiting run at `position` (1 is first; clamped).
    pub fn move_to(&self, run_id: &str, position: i64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(index) = inner.waiting.iter().position(|run| run.run_id == run_id) else {
            return false;
        };
        let run = inner.waiting.remove(index);
        let length = inner.waiting.len() as i64;
        let index = (position - 1).clamp(0, length) as usize;
        inner.waiting.insert(index, run);
        inner.save();
        true
    }

    /// `set_paused`: pause or resume the line.
    pub fn set_paused(&self, paused: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.paused = paused;
        inner.pause_changes += 1;
        inner.save();
    }

    /// Whether the line is paused by hand (`paused`).
    pub fn paused(&self) -> bool {
        self.inner.lock().unwrap().paused
    }

    /// How often the pause was set or lifted (`pause_changes`).
    pub fn pause_changes(&self) -> u64 {
        self.inner.lock().unwrap().pause_changes
    }

    /// `working`: whether a job runs (or holds the turn, paused).
    pub fn working(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        !inner.running.is_empty() || !inner.heavy_tasks().is_empty()
    }

    /// `idle`: whether nothing waits and nothing runs.
    pub fn idle(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.checked_at.is_some()
            && inner.waiting.is_empty()
            && inner.running.is_empty()
            && inner.heavy_tasks().is_empty()
    }

    /// `paused_job`: the title of the job that holds the turn while paused.
    pub fn paused_job(&self) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        let tasks = inner.heavy_tasks();
        if tasks.is_empty() || tasks.iter().any(|task| task.step_key != "paused") {
            return None;
        }
        let keys: HashSet<&str> = tasks.iter().map(|task| task.key.as_str()).collect();
        if inner.running.iter().any(|run| {
            inner
                .live
                .get(&run.run_id)
                .and_then(|live| live.task_key.as_deref())
                .is_none_or(|key| !keys.contains(key))
        }) {
            return None;
        }
        let kind = matching_kind(tasks[0]);
        Some(
            kind.map(|kind| kind.title)
                .unwrap_or_else(|| tasks[0].title.clone()),
        )
    }

    /// `take_ended`: the states of the runs that ended since the last call.
    pub fn take_ended(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock().unwrap().ended)
    }

    /// `memory_now`: what the last tick read and decided.
    pub fn memory_now(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let (limit, machine) = inner
            .reading
            .as_ref()
            .map(|reading| (reading.limit, reading.machine))
            .unwrap_or((None, None));
        json!({
            "level": inner.level.level.as_str(),
            "used": inner.last_used,
            "budget": inner.last_budget,
            "limit": limit,
            "machine": machine,
        })
    }

    /// `running_kinds`: the heavy job kinds running now, as last tick saw
    /// them.
    pub fn running_kinds(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut kinds: BTreeSet<String> =
            inner.running.iter().map(|run| run.kind.clone()).collect();
        for task in &inner.tasks.tasks {
            if task.state != "running" {
                continue;
            }
            if let Some(kind) = matching_kind(task) {
                kinds.insert(kind.kind);
            }
        }
        kinds.into_iter().collect()
    }

    /// `refresh`: read the sources and the memory now and keep them.
    pub fn refresh(&self, sources: bool) -> TaskList {
        let fresh = if sources {
            Some((self.sources)())
        } else {
            None
        };
        let reading = (self.read)();
        let mut inner = self.inner.lock().unwrap();
        let tasks = match fresh {
            Some(tasks) => {
                inner.tasks = tasks.clone();
                inner.sources_clock = Some((self.clock)());
                inner.saw_heavy = tasks
                    .tasks
                    .iter()
                    .any(|task| task.state == "running" && matching_kind(task).is_some());
                tasks
            }
            None => inner.tasks.clone(),
        };
        inner.reading = Some(reading);
        inner.checked_at = Some(now_iso());
        tasks
    }

    fn sources_due(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        let now = (self.clock)();
        if !inner.running.is_empty() || !inner.waiting.is_empty() || inner.saw_heavy {
            return true;
        }
        if let Some(viewed) = inner.viewed_clock
            && now - viewed < WATCHED_SECONDS
        {
            return true;
        }
        match inner.sources_clock {
            Some(last) => now - last >= IDLE_SOURCES_SECONDS,
            None => true,
        }
    }

    /// `tick`: one reading of the sources and the memory, then start what it
    /// may.
    pub fn tick(&self) {
        let tasks = self.refresh(self.sources_due());
        let by_key: HashMap<String, Task> = tasks
            .tasks
            .iter()
            .map(|task| (task.key.clone(), task.clone()))
            .collect();
        let now = (self.clock)();
        let ended = {
            let mut inner = self.inner.lock().unwrap();
            inner.record_samples(&tasks.tasks, now);
            inner.reconcile(&tasks, &by_key, now)
        };
        self.send_notes();
        let reading = if ended > 0 {
            trim();
            let reading = (self.read)();
            self.inner.lock().unwrap().reading = Some(reading);
            reading
        } else {
            self.inner
                .lock()
                .unwrap()
                .reading
                .unwrap_or_else(unknown_reading)
        };

        let mut message: Option<(String, String, String)> = None;
        let level = {
            let mut inner = self.inner.lock().unwrap();
            let now = (self.clock)();
            inner.measure(&reading, &self.settings);
            let used = inner.last_used;
            let budget = inner.last_budget;
            let level = inner.level.update(used, budget, now);
            if level != Level::Hold {
                inner.hold_notified = false;
            } else if !inner.waiting.is_empty() && !inner.hold_notified {
                inner.hold_notified = true;
                message = Some((
                    "memory".to_string(),
                    "Memory is high".to_string(),
                    "Heavy jobs are waiting until memory use drops.".to_string(),
                ));
            }
            level
        };
        if let Some((event, title, text)) = message {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (self.emit)(&event, &title, &text);
            }));
        }
        self.announce_interrupted();
        self.start_waiting(&tasks, level);
    }

    fn announce_interrupted(&self) {
        let titles: Vec<String>;
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.to_announce.is_empty() || inner.configured_clock.is_none() {
                return;
            }
            let configured = inner.configured_clock.unwrap_or(0.0);
            if (self.clock)() - configured < INTERRUPTED_NOTICE_SECONDS {
                return;
            }
            let ids: HashSet<String> = inner.to_announce.drain(..).collect();
            titles = inner
                .interrupted
                .iter()
                .filter(|run| ids.contains(&run.run_id))
                .map(|run| title_of(&run.kind))
                .collect();
        }
        if !titles.is_empty() {
            self.notify(
                &format!("Stopped by a restart: {}", titles.join(", ")),
                "Start them again from the Maintenance page.",
            );
        }
    }

    fn start_waiting(&self, tasks: &TaskList, level: Level) {
        let mut skipped: HashSet<String> = HashSet::new();
        loop {
            let (run, index, start, loaded) = {
                let mut inner = self.inner.lock().unwrap();
                if inner.paused || inner.resume_pending(&self.clock) {
                    return;
                }
                let Some(run) = inner
                    .waiting
                    .iter()
                    .find(|run| !skipped.contains(&run.run_id))
                    .cloned()
                else {
                    return;
                };
                if !inner.free_slot(&tasks.tasks, level) {
                    return;
                }
                let index = inner
                    .waiting
                    .iter()
                    .position(|waiting| waiting.run_id == run.run_id)
                    .unwrap_or(0);
                inner.waiting.remove(index);
                let start = inner.starts.remove(&run.run_id);
                let loaded = inner.loaded.contains(&run.run_id);
                inner.mark_started(run.clone(), tasks, (self.clock)());
                inner.save();
                (run, index, start, loaded)
            };
            // A held start: made from the registry now, or a "not ready" one.
            let built: Result<Start, CannotRebuild> = match start {
                Some(start) => Ok(start),
                None => Inner::build(&run.kind, &run.options),
            };
            let mut start = match built {
                Ok(start) => start,
                // It cannot be made again from its saved options: it is
                // stopped, not failed, and the next run goes.
                Err(err) => {
                    let mut inner = self.inner.lock().unwrap();
                    let restarted =
                        inner.interrupt(run.clone(), Some(clip(err.message(), 200)), loaded);
                    inner.drops.push(run.clone());
                    inner.save();
                    drop(inner);
                    self.send_drops();
                    if !restarted {
                        self.notify(
                            &format!("Could not start: {}", title_of(&run.kind)),
                            "It cannot be started again from its saved options. Start it again from the Maintenance page.",
                        );
                    }
                    continue;
                }
            };
            match start() {
                Ok(_) => {}
                Err(StartError::NotReady) => {
                    let mut inner = self.inner.lock().unwrap();
                    if let Some(mut moved) = remove_by_id(&mut inner.running, &run.run_id) {
                        inner.live.remove(&run.run_id);
                        moved.state = "waiting".into();
                        moved.started_at = None;
                        inner.waiting.insert(index, moved);
                    }
                    inner.starts.insert(run.run_id.clone(), start);
                    inner.save();
                    skipped.insert(run.run_id);
                }
                Err(err) => {
                    let (text, code) = refusal(&err);
                    let mut inner = self.inner.lock().unwrap();
                    let mut run = run.clone();
                    if let Some(code) = code {
                        // The page says it in the reader's language.
                        run.error_code = Some(code);
                    }
                    inner.finish(run.clone(), "failed", Some(text.clone()));
                    inner.drops.push(run.clone());
                    inner.save();
                    drop(inner);
                    self.notify(
                        &format!("Could not start: {}", title_of(&run.kind)),
                        &format!(
                            "It waited its turn, then failed to start: {}",
                            if text.is_empty() { "error" } else { &text }
                        ),
                    );
                    self.send_notes();
                }
            }
        }
    }

    /// `view`: the page's reading of the line.
    pub fn view(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let mut running: Vec<Value> = Vec::new();
        for run in &inner.running {
            let mut info = serde_json::to_value(run).unwrap_or_else(|_| json!({}));
            let key = inner
                .live
                .get(&run.run_id)
                .and_then(|live| live.task_key.clone());
            if let Some(object) = info.as_object_mut() {
                object.insert("task_key".into(), json!(key));
                let (done, total) = key
                    .as_deref()
                    .and_then(|key| inner.progress.get(key))
                    .copied()
                    .unwrap_or((0, 0));
                object.insert("progress".into(), json!({"done": done, "total": total}));
                object.insert(
                    "eta_seconds".into(),
                    match key {
                        Some(key) => json!(inner.eta(&key, done, total)),
                        None => Value::Null,
                    },
                );
            }
            running.push(info);
        }
        let waiting: Vec<Value> = inner
            .waiting
            .iter()
            .enumerate()
            .map(|(index, run)| {
                let mut info = serde_json::to_value(run).unwrap_or_else(|_| json!({}));
                if let Some(object) = info.as_object_mut() {
                    object.insert("position".into(), json!(index + 1));
                }
                info
            })
            .collect();
        let reading = inner.reading.as_ref().map(|reading| {
            json!({
                "used": reading.used,
                "limit": reading.limit,
                "machine": reading.machine,
                "source": reading.source.as_str(),
            })
        });
        let kinds: Map<String, Value> = jobs::specs_view()
            .into_iter()
            .map(|(name, spec)| {
                (
                    name,
                    json!({"title": spec.title, "screen": spec.screen, "section": spec.section}),
                )
            })
            .collect();
        json!({
            "checked_at": inner.checked_at,
            "tasks": inner.tasks.tasks.iter().map(Task::to_value).collect::<Vec<_>>(),
            "reading": reading,
            "level": inner.level.level.as_str(),
            "paused": inner.paused,
            "held": inner.level.level == Level::Hold && !inner.waiting.is_empty(),
            "used": inner.last_used,
            "budget": inner.last_budget,
            "slots": slots(inner.level.level, inner.last_used, inner.last_budget),
            "running": running,
            "waiting": waiting,
            "interrupted": inner.interrupted,
            "history": inner.history,
            "kinds": kinds,
        })
    }

    /// `eta_seconds`: the estimated seconds left of a running task.
    pub fn eta_seconds(&self, task_key: &str, done: i64, total: i64) -> Option<i64> {
        self.inner.lock().unwrap().eta(task_key, done, total)
    }
}

impl Inner {
    fn new(sustain_seconds: f64) -> Self {
        Self {
            path: None,
            level: MemoryLevel::new(sustain_seconds),
            running: Vec::new(),
            waiting: Vec::new(),
            interrupted: Vec::new(),
            history: Vec::new(),
            live: HashMap::new(),
            starts: HashMap::new(),
            samples: HashMap::new(),
            progress: HashMap::new(),
            hold_notified: false,
            paused: false,
            pause_changes: 0,
            last_used: None,
            last_budget: None,
            tasks: TaskList::default(),
            reading: None,
            checked_at: None,
            sources_clock: None,
            viewed_clock: None,
            saw_heavy: false,
            to_announce: Vec::new(),
            loaded: HashSet::new(),
            configured_clock: None,
            seq: 0,
            notes: Vec::new(),
            drops: Vec::new(),
            ended: Vec::new(),
        }
    }

    /// `_save` (lock held).
    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let data = json!({
            "running": self.running,
            "waiting": self.waiting,
            "interrupted": self.interrupted,
            "history": self.history,
            "paused": self.paused,
        });
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let tmp = path.with_extension("tmp");
        let text = serde_json::to_string_pretty(&data).unwrap_or_default();
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// `_new_run`. Counts requests, so "queued after" never ties.
    fn new_run(seq: &mut i64, kind: &str, options: Option<Value>) -> Run {
        *seq += 1;
        let mut run = Run {
            run_id: new_run_id(),
            kind: kind.to_string(),
            options: options
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({})),
            state: "waiting".into(),
            requested_at: now_iso(),
            seq: *seq,
            started_at: None,
            finished_at: None,
            error: None,
            hand_fix: false,
            resumed: false,
            cause_kind: None,
            cause_state: None,
            error_code: None,
            extra: Map::new(),
        };
        if let Some(spec) = jobs::get(kind)
            && spec.hand_fix
        {
            run.hand_fix = true;
        }
        run
    }

    /// `_build`: make the start of a run from the registry.
    fn build(kind: &str, options: &Value) -> Result<Start, CannotRebuild> {
        let Some(spec) = jobs::get(kind) else {
            return Err(CannotRebuild::new(format!("Unknown job: {kind}")));
        };
        (spec.build)(options)
    }

    /// `_heavy_tasks`: the heavy tasks running at the last reading.
    fn heavy_tasks(&self) -> Vec<&Task> {
        self.tasks
            .tasks
            .iter()
            .filter(|task| task.state == "running" && matching_kind(task).is_some())
            .collect()
    }

    /// `_measure` (lock held).
    fn measure(&mut self, reading: &MemoryReading, settings: &Settings) {
        let setting = settings()
            .get("memory_budget_gb")
            .map(as_float)
            .unwrap_or(0.0);
        self.last_used = reading.used;
        self.last_budget = budget_bytes(setting, reading);
    }

    /// `_heavy_running`: heavy tasks running, plus started runs whose task is
    /// not there yet.
    fn heavy_running(&self, tasks: &[Task]) -> usize {
        let mut heavy: HashMap<String, &Task> = HashMap::new();
        for task in tasks {
            if task.state == "running" && matching_kind(task).is_some() {
                heavy.insert(task.key.clone(), task);
            }
        }
        let keys: HashSet<&String> = heavy.keys().collect();
        let mut claimed: HashSet<String> = self
            .live
            .values()
            .filter_map(|live| live.task_key.clone())
            .filter(|key| keys.contains(key))
            .collect();
        let mut free: BTreeSet<String> = heavy
            .keys()
            .filter(|key| !claimed.contains(*key))
            .cloned()
            .collect();
        let mut extra = 0;
        for run in &self.running {
            let Some(live) = self.live.get(&run.run_id) else {
                continue;
            };
            if live.task_key.is_some() {
                continue;
            }
            let Some(kind) = jobs::get(&run.kind) else {
                continue;
            };
            let candidate = free
                .iter()
                .find(|key| {
                    !live.ignore.contains(*key)
                        && heavy.get(*key).is_some_and(|task| matches(&kind, task))
                })
                .cloned();
            match candidate {
                Some(key) => {
                    free.remove(&key);
                    claimed.insert(key);
                }
                None => extra += 1,
            }
        }
        claimed.len() + free.len() + extra
    }

    /// `_free_slot`: whether a slot is free at `level`.
    fn free_slot(&self, tasks: &[Task], level: Level) -> bool {
        self.heavy_running(tasks) < slots(level, self.last_used, self.last_budget)
    }

    /// `_mark_started`.
    fn mark_started(&mut self, mut run: Run, tasks: &TaskList, now: f64) {
        run.state = "running".into();
        run.started_at = Some(now_iso());
        let run_id = run.run_id.clone();
        let kind = run.kind.clone();
        self.running.push(run);
        self.loaded.remove(&run_id);
        let ignore: HashSet<String> = tasks
            .tasks
            .iter()
            .filter(|task| task.state == "running")
            .map(|task| task.key.clone())
            .collect();
        let seen: HashMap<String, String> = tasks
            .tasks
            .iter()
            .map(|task| (task.key.clone(), task.state.clone()))
            .collect();
        let blind =
            jobs::get(&kind).is_some_and(|spec| tasks.failed_kinds.contains(&spec.task_kind));
        self.live.insert(
            run_id,
            Live {
                started_clock: now,
                ignore,
                seen,
                blind,
                task_key: None,
            },
        );
    }

    /// `_finish`.
    fn finish(&mut self, mut run: Run, state: &str, error: Option<String>) {
        remove_by_id(&mut self.running, &run.run_id);
        self.live.remove(&run.run_id);
        self.starts.remove(&run.run_id);
        run.state = state.to_string();
        run.finished_at = Some(now_iso());
        run.error = error.filter(|text| !text.is_empty());
        self.history.insert(0, run.clone());
        self.history.truncate(HISTORY_MAX);
        self.ended.push(state.to_string());
        if state == "failed" || state == "stopped" {
            self.skip_dependents(&run, state);
        }
    }

    /// `_skip_dependents`.
    fn skip_dependents(&mut self, run: &Run, state: &str) {
        let title = match jobs::get(&run.kind) {
            Some(spec) => spec.title,
            None => run.kind.clone(),
        };
        let seq = run.seq;
        let mut index = 0;
        while index < self.waiting.len() {
            let other = &self.waiting[index];
            let skip = jobs::get(&other.kind).is_some_and(|spec| {
                spec.after.iter().any(|after| after == &run.kind) && other.seq > seq
            });
            if !skip {
                index += 1;
                continue;
            }
            let mut other = self.waiting.remove(index);
            let other_title = jobs::get(&other.kind)
                .map(|spec| spec.title)
                .unwrap_or_default();
            other.cause_kind = Some(run.kind.clone());
            other.cause_state = Some(state.to_string());
            self.finish(other.clone(), "skipped", Some(format!("{title} {state}")));
            self.drops.push(other);
            self.notes.push((
                format!("Skipped: {other_title}"),
                format!("It needs {title}, which {state}."),
            ));
        }
    }

    /// `_interrupt`.
    fn interrupt(&mut self, mut run: Run, error: Option<String>, restarted: bool) -> bool {
        remove_by_id(&mut self.running, &run.run_id);
        self.live.remove(&run.run_id);
        self.starts.remove(&run.run_id);
        run.state = "interrupted".into();
        run.started_at = None;
        run.error = error.filter(|text| !text.is_empty());
        self.clear_interrupted(&run.kind, Some(&run.options));
        let run_id = run.run_id.clone();
        self.interrupted.push(run);
        if restarted {
            self.to_announce.push(run_id);
        }
        restarted
    }

    /// `_clear_interrupted`.
    fn clear_interrupted(&mut self, kind: &str, options: Option<&Value>) {
        let slot = jobs::slot_of(kind, options);
        let mut keep = Vec::new();
        for row in std::mem::take(&mut self.interrupted) {
            let row_slot = jobs::slot_of(&row.kind, Some(&row.options));
            if row.kind == kind && row_slot == slot {
                self.drops.push(row);
            } else {
                keep.push(row);
            }
        }
        self.interrupted = keep;
    }

    /// `_join`: a request joins a waiting run of its unique kind.
    fn join(&mut self, run_id: &str, spec: &JobSpec, options: Option<&Value>, has_start: bool) {
        let Some(merge) = &spec.merge else {
            return;
        };
        let Some(options) = options else {
            return;
        };
        let Some(run) = self.waiting.iter_mut().find(|run| run.run_id == run_id) else {
            return;
        };
        let current = run.options.clone();
        run.options = merge(&current, options);
        if !has_start {
            self.starts.remove(run_id);
        }
        self.save();
    }

    /// `_waiting_answer`.
    fn waiting_answer(&self, run_id: &str) -> Value {
        let position = self
            .waiting
            .iter()
            .position(|run| run.run_id == run_id)
            .map(|index| index + 1);
        json!({
            "run_id": run_id,
            "state": "waiting",
            "position": position,
            "result": Value::Null,
            "ahead_title": self.ahead_title(run_id),
        })
    }

    /// `_ahead_title`.
    fn ahead_title(&self, run_id: &str) -> Option<String> {
        let index = self.waiting.iter().position(|run| run.run_id == run_id)?;
        let ahead = if index > 0 {
            self.waiting.get(index - 1)
        } else {
            self.running.last()
        }?;
        Some(match jobs::get(&ahead.kind) {
            Some(spec) => spec.title,
            None => ahead.kind.clone(),
        })
    }

    /// `_resume_pending`.
    fn resume_pending(&self, clock: &Clock) -> bool {
        let Some(configured) = self.configured_clock else {
            return false;
        };
        if clock() - configured >= RESUME_GRACE_SECONDS {
            return false;
        }
        self.waiting.iter().any(|run| run.resumed)
    }

    /// `_record_samples`.
    fn record_samples(&mut self, tasks: &[Task], now: f64) {
        let mut live = HashSet::new();
        for task in tasks {
            if task.state != "running" || matching_kind(task).is_none() {
                continue;
            }
            live.insert(task.key.clone());
            let samples = self.samples.entry(task.key.clone()).or_default();
            samples.push((now, task.done));
            self.progress
                .insert(task.key.clone(), (task.done, task.total));
            let cut = now - SAMPLE_WINDOW;
            while samples.len() > 2 && samples[1].0 < cut {
                samples.remove(0);
            }
        }
        let keep: Vec<String> = self
            .samples
            .keys()
            .filter(|key| !live.contains(*key))
            .cloned()
            .collect();
        for key in keep {
            self.samples.remove(&key);
            self.progress.remove(&key);
        }
    }

    /// `_reconcile`.
    fn reconcile(&mut self, tasks: &TaskList, by_key: &HashMap<String, Task>, now: f64) -> usize {
        let mut ended = 0;
        self.drop_resumed(&tasks.tasks);
        let mut claimed: HashSet<String> = self
            .live
            .values()
            .filter_map(|live| live.task_key.clone())
            .collect();
        let running_ids: Vec<String> = self.running.iter().map(|run| run.run_id.clone()).collect();
        for run_id in running_ids {
            let kind = match self
                .running
                .iter()
                .find(|run| run.run_id == run_id)
                .and_then(|run| jobs::get(&run.kind))
            {
                Some(kind) => kind,
                None => continue,
            };
            if self
                .live
                .get(&run_id)
                .and_then(|live| live.task_key.clone())
                .is_none()
                && let Some(live) = self.live.get(&run_id).cloned()
                && let Some(task) = Inner::task_of(&live, &kind, &tasks.tasks, &claimed)
            {
                let key = task.key;
                if let Some(live) = self.live.get_mut(&run_id) {
                    live.task_key = Some(key.clone());
                }
                claimed.insert(key);
            }
            let task_key = self
                .live
                .get(&run_id)
                .and_then(|live| live.task_key.clone());
            match task_key {
                Some(key) => {
                    let task = by_key.get(&key);
                    if task.is_none() {
                        let run = remove_by_id(&mut self.running, &run_id);
                        if let Some(run) = run {
                            self.finish(run, "done", None);
                            ended += 1;
                        }
                        continue;
                    }
                    let task = task.unwrap();
                    if task.state == "running" {
                        continue;
                    }
                    let state = if ["done", "stopped", "failed"].contains(&task.state.as_str()) {
                        task.state.clone()
                    } else {
                        "done".to_string()
                    };
                    let error = if state == "failed" {
                        Some(task.error.clone())
                    } else {
                        None
                    };
                    let run = remove_by_id(&mut self.running, &run_id);
                    if let Some(run) = run {
                        self.finish(run, &state, error);
                        ended += 1;
                    }
                }
                None => {
                    let started = self
                        .live
                        .get(&run_id)
                        .map(|live| live.started_clock)
                        .unwrap_or(now);
                    if now - started >= GRACE_SECONDS {
                        let run = remove_by_id(&mut self.running, &run_id);
                        if let Some(run) = run {
                            self.finish(run, "done", None);
                            ended += 1;
                        }
                    }
                }
            }
        }
        let adopted = self.adopt_resumed(tasks, &mut claimed, now);
        if ended > 0 || adopted {
            self.save();
        }
        ended
    }

    /// `_task_of`.
    fn task_of(
        live: &Live,
        kind: &JobSpec,
        tasks: &[Task],
        claimed: &HashSet<String>,
    ) -> Option<Task> {
        let free: Vec<&Task> = tasks
            .iter()
            .filter(|task| {
                !live.ignore.contains(&task.key)
                    && !claimed.contains(&task.key)
                    && matches(kind, task)
            })
            .collect();
        for task in &free {
            if task.state == "running" {
                return Some((*task).clone());
            }
        }
        if live.blind {
            return None;
        }
        for task in &free {
            if live.seen.get(&task.key) != Some(&task.state) {
                return Some((*task).clone());
            }
        }
        None
    }

    /// `_adopt_resumed`.
    fn adopt_resumed(&mut self, tasks: &TaskList, claimed: &mut HashSet<String>, now: f64) -> bool {
        let mut adopted = false;
        for task in &tasks.tasks {
            if task.state != "running" || claimed.contains(&task.key) {
                continue;
            }
            if matching_kind(task).is_none() {
                continue;
            }
            let matching: Vec<String> = self
                .waiting
                .iter()
                .filter(|run| jobs::get(&run.kind).is_some_and(|spec| matches(&spec, task)))
                .map(|run| {
                    if run.resumed {
                        format!("1{}", run.run_id)
                    } else {
                        format!("0{}", run.run_id)
                    }
                })
                .collect();
            if matching.is_empty() {
                continue;
            }
            // A resumed run is preferred, then the one nearest the front.
            let chosen = matching
                .iter()
                .filter(|marker| marker.starts_with('1'))
                .min()
                .cloned()
                .unwrap_or_else(|| matching[0].clone());
            let run_id = chosen[1..].to_string();
            let index = self
                .waiting
                .iter()
                .position(|run| run.run_id == run_id)
                .unwrap_or(0);
            let run = self.waiting.remove(index);
            self.starts.remove(&run_id);
            self.mark_started(run, tasks, now);
            if let Some(live) = self.live.get_mut(&run_id) {
                live.task_key = Some(task.key.clone());
            }
            claimed.insert(task.key.clone());
            adopted = true;
        }
        adopted
    }

    /// `_drop_resumed`.
    fn drop_resumed(&mut self, tasks: &[Task]) {
        let mut keep = Vec::new();
        let before = self.interrupted.len();
        for run in std::mem::take(&mut self.interrupted) {
            let resumed = jobs::get(&run.kind).is_some_and(|kind| {
                tasks
                    .iter()
                    .any(|task| task.state == "running" && matches(&kind, task))
            });
            if resumed {
                continue;
            }
            keep.push(run);
        }
        self.interrupted = keep;
        if self.interrupted.len() != before {
            self.save();
        }
    }

    /// `_eta`.
    fn eta(&self, task_key: &str, done: i64, total: i64) -> Option<i64> {
        let samples = self.samples.get(task_key)?;
        if samples.len() < 2 || total <= 0 {
            return None;
        }
        let newest = samples.last()?.0;
        let recent: Vec<&(f64, i64)> = samples
            .iter()
            .filter(|sample| sample.0 >= newest - SAMPLE_WINDOW)
            .collect();
        if recent.len() < 2 {
            return None;
        }
        let (t0, d0) = *recent.first()?;
        let (t1, d1) = *recent.last()?;
        if t1 - t0 < SAMPLE_MIN_SPAN || d1 <= d0 {
            return None;
        }
        let speed = (d1 - d0) as f64 / (t1 - t0);
        Some(((total - done) as f64 / speed).round().max(0.0) as i64)
    }
}

/// `setting = float(settings.get('memory_budget_gb') or 0)`.
fn as_float(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::Bool(true) => 1.0,
        Value::String(text) => text.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// The process-wide coordinator (Python's `coordinator` module variable).
///
/// Python assigns this module variable directly and the tests both set and
/// clear it, so it is a plain mutex-held slot rather than a `OnceLock`.
static COORDINATOR: Mutex<Option<Arc<Coordinator>>> = Mutex::new(None);

/// The coordinator the routes set at startup, if any.
pub fn coordinator() -> Option<Arc<Coordinator>> {
    COORDINATOR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Set (or clear) the coordinator (`coordinator_module.coordinator = coord`).
pub fn set_coordinator(coordinator: Option<Arc<Coordinator>>) {
    *COORDINATOR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = coordinator;
}

#[cfg(test)]
mod tests {
    //! Mirrors `tests/test_maintenance_coordinator.py`.
    //!
    //! The five `gate.*` tests live at the end: they set the process-wide
    //! `coordinator` and call `gate.queue_scheduled` / `gate.waiting_response`
    //! / `gate.queue_scheduled_or_start`.

    use super::*;
    use crate::maintenance::gate;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    /// A unique temporary file under the system temp dir. No `tempfile`
    /// crate in the workspace, so this is the same pattern `memory.rs` uses.
    fn temp_path(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "downtify-coordinator-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("maintenance.json")
    }

    fn doctor(state: &str, key: &str, done: i64, total: i64) -> Task {
        Task {
            key: key.into(),
            kind: "doctor".into(),
            title: "Doctor health check".into(),
            state: state.into(),
            done,
            total,
            ..Default::default()
        }
    }

    fn formats_task(state: &str) -> Task {
        Task {
            key: "doctor:formats".into(),
            kind: "doctor".into(),
            title: "Doctor: find formats".into(),
            state: state.into(),
            ..Default::default()
        }
    }

    fn upgrade_task(state: &str) -> Task {
        Task {
            key: "upgrade:7:run".into(),
            kind: "upgrade".into(),
            title: "Library upgrade".into(),
            state: state.into(),
            ..Default::default()
        }
    }

    fn task_for(kind: &str, state: &str) -> Task {
        Task {
            key: format!("doctor:{kind}"),
            kind: "doctor".into(),
            title: kind.into(),
            state: state.into(),
            ..Default::default()
        }
    }

    fn start_null() -> Start {
        Box::new(|| Ok(Value::Null))
    }

    fn start_refused(text: &str) -> Start {
        let text = text.to_string();
        Box::new(move || {
            Err(StartError::Refused {
                text: text.clone(),
                code: None,
            })
        })
    }

    fn start_not_ready() -> Start {
        Box::new(|| Err(StartError::NotReady))
    }

    fn build_value(value: Value) -> jobs::Build {
        Arc::new(move |_options: &Value| {
            let value = value.clone();
            Ok(Box::new(move || Ok(value.clone())))
        })
    }

    /// Python's `str.title()`: the first letter of each run of letters is
    /// upper case, the rest lower case (a non-letter starts a new run).
    fn title_case(text: &str) -> String {
        let mut out = String::new();
        let mut at_start = true;
        for ch in text.chars() {
            if ch.is_alphabetic() {
                if at_start {
                    out.extend(ch.to_uppercase());
                } else {
                    out.extend(ch.to_lowercase());
                }
                at_start = false;
            } else {
                out.push(ch);
                at_start = true;
            }
        }
        out
    }

    /// `_spec`: a test kind whose task is a Doctor task titled after the
    /// kind.
    fn spec_of(kind: &str) -> JobSpec {
        JobSpec::new(kind, title_case(kind), "Settings", "doctor", kind)
    }

    /// `_with_after`: the registered kind, with its dependencies.
    fn with_after(kind: &str, after: &[&str]) -> JobSpec {
        let mut spec = jobs::get(kind).expect("a registered kind");
        spec.after = after.iter().map(|name| (*name).to_string()).collect();
        spec
    }

    fn rows(view: &Value, key: &str) -> Vec<Value> {
        view.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn kinds_of(rows: &[Value]) -> Vec<String> {
        rows.iter()
            .map(|row| row["kind"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn run_ids(rows: &[Value]) -> Vec<String> {
        rows.iter()
            .map(|row| row["run_id"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn states_of(rows: &[Value]) -> Vec<String> {
        rows.iter()
            .map(|row| row["state"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The Python test suite's `Rig`: a coordinator whose sources, memory,
    /// clock and notifications all read the shared state a test pokes.
    struct Rig {
        tasks: Arc<Mutex<Vec<Task>>>,
        now: Arc<Mutex<f64>>,
        used: Arc<Mutex<f64>>,
        events: Arc<Mutex<Vec<(String, String, String)>>>,
        reads: Arc<Mutex<usize>>,
        path: Option<PathBuf>,
        coord: Arc<Coordinator>,
    }

    impl Rig {
        fn new(path: Option<PathBuf>, used: f64) -> Self {
            let tasks = Arc::new(Mutex::new(Vec::new()));
            let now = Arc::new(Mutex::new(1000.0_f64));
            let used_share = Arc::new(Mutex::new(used));
            let events = Arc::new(Mutex::new(Vec::new()));
            let reads = Arc::new(Mutex::new(0_usize));

            let sources: Sources = {
                let tasks = tasks.clone();
                let reads = reads.clone();
                Arc::new(move || {
                    *reads.lock().unwrap() += 1;
                    TaskList {
                        tasks: tasks.lock().unwrap().clone(),
                        failed_kinds: BTreeSet::new(),
                    }
                })
            };
            let settings: Settings = Arc::new(|| json!({"memory_budget_gb": 1}));
            let read: Read = {
                let used = used_share.clone();
                Arc::new(move || MemoryReading {
                    used: Some((*used.lock().unwrap() * GB) as i64),
                    limit: None,
                    machine: None,
                    source: MemorySource::Unknown,
                })
            };
            let clock: Clock = {
                let now = now.clone();
                Arc::new(move || *now.lock().unwrap())
            };
            let emit: Emit = {
                let events = events.clone();
                Arc::new(move |event: &str, title: &str, text: &str| {
                    events.lock().unwrap().push((
                        event.to_string(),
                        title.to_string(),
                        text.to_string(),
                    ));
                })
            };
            let coord = Arc::new(
                Coordinator::new(sources, settings)
                    .with_read(read)
                    .with_clock(clock)
                    .with_emit(emit),
            );
            if let Some(path) = path.as_deref() {
                coord.configure(Some(path));
            }
            Self {
                tasks,
                now,
                used: used_share,
                events,
                reads,
                path,
                coord,
            }
        }

        fn set_tasks(&self, tasks: Vec<Task>) {
            *self.tasks.lock().unwrap() = tasks;
        }

        fn push_task(&self, task: Task) {
            self.tasks.lock().unwrap().push(task);
        }

        fn clear_tasks(&self) {
            self.tasks.lock().unwrap().clear();
        }

        fn add_now(&self, seconds: f64) {
            *self.now.lock().unwrap() += seconds;
        }

        fn set_used(&self, used: f64) {
            *self.used.lock().unwrap() = used;
        }

        fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }

        /// `_maintenance(rig)`: the `(title, text)` of the maintenance
        /// notifications.
        fn maintenance(&self) -> Vec<(String, String)> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter(|(event, _title, _text)| event == "maintenance")
                .map(|(_event, title, text)| (title.clone(), text.clone()))
                .collect()
        }

        fn waiting_kinds(&self) -> Vec<String> {
            kinds_of(&rows(&self.coord.view(), "waiting"))
        }

        /// `_three_waiting`: request three kinds that all wait, and hand
        /// back the line's kinds.
        fn three_waiting(&self) -> Vec<String> {
            for kind in ["doctor_health", "doctor_broken", "loudness"] {
                self.coord
                    .request(kind, Some(start_null()), None, false, false)
                    .unwrap();
            }
            self.waiting_kinds()
        }
    }

    fn history_of(coord: &Coordinator) -> Vec<Value> {
        rows(&coord.view(), "history")
    }

    fn interrupted_of(coord: &Coordinator) -> Vec<Value> {
        rows(&coord.view(), "interrupted")
    }

    // ── starting, waiting and the line ─────────────────────────────────

    #[test]
    fn starts_at_once_when_free() {
        let rig = Rig::new(None, 0.1);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Ok(json!("ok"))
        });
        let out = rig
            .coord
            .request("doctor_health", Some(start), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        assert_eq!(out["result"], json!("ok"));
        assert_eq!(*calls.lock().unwrap(), vec![1]);
    }

    #[test]
    fn two_jobs_never_run_together_even_with_low_memory() {
        let rig = Rig::new(None, 0.05);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let out = rig
            .coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
    }

    #[test]
    fn second_heavy_job_waits_then_starts_when_first_ends() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Ok(Value::Null)
        });
        let out = rig
            .coord
            .request("upgrade_scan", Some(start), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        assert_eq!(out["position"], json!(1));
        assert!(calls.lock().unwrap().is_empty());
        rig.set_tasks(vec![doctor("done", "doctor:1", 0, 0)]);
        rig.coord.tick();
        assert_eq!(*calls.lock().unwrap(), vec![1]);
    }

    #[test]
    fn same_kind_not_queued_twice() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let a = rig
            .coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        let b = rig
            .coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(a["run_id"], b["run_id"]);
        assert_eq!(rows(&rig.coord.view(), "waiting").len(), 1);
    }

    #[test]
    fn hold_blocks_new_starts_and_emits_once() {
        let rig = Rig::new(None, 0.9);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Ok(Value::Null)
        });
        let out = rig
            .coord
            .request("doctor_health", Some(start), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        for _ in 0..3 {
            rig.coord.tick();
        }
        assert!(calls.lock().unwrap().is_empty());
        let memory = rig
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(event, _, _)| event == "memory")
            .count();
        assert_eq!(memory, 1);
    }

    #[test]
    fn failed_start_moves_line_on() {
        let rig = Rig::new(None, 0.9);
        let started = Arc::new(Mutex::new(Vec::new()));
        rig.coord
            .request(
                "upgrade_run",
                Some(start_refused("nothing scanned")),
                None,
                false,
                false,
            )
            .unwrap();
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Ok(Value::Null)
        });
        rig.coord
            .request("doctor_health", Some(start), None, false, false)
            .unwrap();
        rig.set_used(0.1);
        rig.add_now(100.0);
        rig.coord.tick();
        rig.add_now(100.0);
        rig.coord.tick();
        let view = rig.coord.view();
        let failed: Vec<Value> = rows(&view, "history")
            .into_iter()
            .filter(|row| row["state"] == json!("failed"))
            .collect();
        assert!(!failed.is_empty());
        assert_eq!(failed[0]["error"], json!("nothing scanned"));
        assert_eq!(*started.lock().unwrap(), vec![1]);
    }

    #[test]
    fn waiting_runs_still_wait_after_reload() {
        let path = temp_path("reload");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.9);
        let view = again.coord.view();
        assert_eq!(interrupted_of(&again.coord).len(), 0);
        assert_eq!(
            kinds_of(&rows(&view, "waiting")),
            vec!["doctor_health", "loudness"]
        );
        assert!(
            states_of(&rows(&view, "waiting"))
                .iter()
                .all(|state| state == "waiting")
        );
    }

    #[test]
    fn eta_from_recent_speed() {
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 100, 3100)]);
        rig.coord.tick();
        rig.add_now(120.0);
        rig.set_tasks(vec![doctor("running", "doctor:1", 700, 3100)]);
        rig.coord.tick();
        assert_eq!(rig.coord.eta_seconds("doctor:1", 700, 3100), Some(480));
        assert_eq!(rig.coord.eta_seconds("nope", 1, 10), None);
    }

    #[test]
    fn light_tasks_never_count_as_heavy() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![Task {
            key: "ratings:1".into(),
            kind: "ratings".into(),
            title: "Star ratings".into(),
            state: "running".into(),
            ..Default::default()
        }]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Ok(Value::Null)
        });
        let out = rig
            .coord
            .request("doctor_health", Some(start), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        assert_eq!(*calls.lock().unwrap(), vec![1]);
    }

    #[test]
    fn started_run_takes_a_slot_and_ends_with_its_task() {
        let rig = Rig::new(None, 0.5);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        let out = rig
            .coord
            .request("upgrade_scan", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord.tick();
        assert_eq!(rows(&rig.coord.view(), "running").len(), 1);
        rig.set_tasks(vec![doctor("failed", "doctor:1", 0, 0)]);
        rig.coord.tick();
        assert_eq!(history_of(&rig.coord)[0]["state"], json!("failed"));
    }

    #[test]
    fn started_run_without_task_ends_after_grace() {
        let rig = Rig::new(None, 0.5);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.add_now(31.0);
        rig.coord.tick();
        let history = history_of(&rig.coord);
        assert_eq!(history[0]["state"], json!("done"));
        assert_eq!(history[0]["error"], Value::Null);
    }

    #[test]
    fn heavy_kinds_match_real_task_titles() {
        assert_eq!(
            jobs::get("doctor_formats").unwrap().task_title_prefix,
            "Doctor: find formats"
        );
        assert_eq!(jobs::get("upgrade_scan").unwrap().task_kind, "upgrade");
    }

    #[test]
    fn outside_task_is_not_absorbed_by_pending_runs() {
        let rig = Rig::new(None, 0.9);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let starts = Arc::new(Mutex::new(Vec::new()));
        let a = starts.clone();
        let sa: Start = Box::new(move || {
            a.lock().unwrap().push("a");
            Ok(Value::Null)
        });
        let b = starts.clone();
        let sb: Start = Box::new(move || {
            b.lock().unwrap().push("b");
            Ok(Value::Null)
        });
        rig.coord
            .request("upgrade_scan", Some(sa), None, false, false)
            .unwrap();
        rig.coord
            .request("loudness", Some(sb), None, false, false)
            .unwrap();
        rig.set_used(0.1);
        rig.add_now(100.0);
        rig.coord.tick();
        rig.add_now(100.0);
        rig.coord.tick();
        assert!(starts.lock().unwrap().is_empty());
        rig.clear_tasks();
        rig.coord.tick();
        assert_eq!(starts.lock().unwrap().len(), 1);
    }

    #[test]
    fn not_ready_run_keeps_its_place_and_does_not_block_the_line() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let tries = Arc::new(Mutex::new(Vec::new()));
        let recorded = tries.clone();
        let not_ready: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Err(StartError::NotReady)
        });
        rig.coord
            .request("doctor_broken", Some(not_ready), None, false, false)
            .unwrap();
        let started = Arc::new(Mutex::new(Vec::new()));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("upgrade");
            Ok(Value::Null)
        });
        rig.coord
            .request("upgrade_scan", Some(start), None, false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        assert_eq!(*tries.lock().unwrap(), vec![1]);
        assert_eq!(*started.lock().unwrap(), vec!["upgrade"]);
        let view = rig.coord.view();
        assert_eq!(kinds_of(&rows(&view, "waiting")), vec!["doctor_broken"]);
        assert_eq!(rows(&view, "history").len(), 0);
    }

    #[test]
    fn corrupt_json_is_ignored() {
        let path = temp_path("corrupt");
        std::fs::write(
            &path,
            "{\"running\": 5, \"waiting\": \"x\", \"history\": 5}",
        )
        .unwrap();
        let rig = Rig::new(Some(path.clone()), 0.1);
        assert_eq!(interrupted_of(&rig.coord).len(), 0);
        std::fs::write(
            &path,
            "{\"running\": [{\"kind\": \"doctor_health\"}, 7, \
             {\"run_id\": \"a\", \"kind\": 3}, \
             {\"run_id\": \"b\", \"kind\": \"loudness\"}], \
             \"history\": [{\"run_id\": \"h\"}, {\"run_id\": \"i\", \"kind\": \"loudness\"}]}",
        )
        .unwrap();
        let rig = Rig::new(Some(path.clone()), 0.1);
        let view = rig.coord.view();
        assert_eq!(interrupted_of(&rig.coord).len(), 0);
        assert_eq!(run_ids(&rows(&view, "waiting")), vec!["b"]);
        assert_eq!(run_ids(&rows(&view, "history")), vec!["i"]);
        std::fs::write(&path, "[1, 2]").unwrap();
        assert_eq!(
            rows(&Rig::new(Some(path), 0.1).coord.view(), "waiting").len(),
            0
        );
    }

    #[test]
    fn a_waiting_run_is_not_doubled_by_restarts() {
        let path = temp_path("doubled");
        let mut rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        for _ in 0..3 {
            rig = Rig::new(Some(path.clone()), 0.9);
            rig.coord
                .request("doctor_health", Some(start_null()), None, false, false)
                .unwrap();
        }
        let again = Rig::new(Some(path), 0.9);
        assert_eq!(again.waiting_kinds(), vec!["doctor_health"]);
        assert_eq!(interrupted_of(&again.coord).len(), 0);
    }

    #[test]
    fn start_again_drops_the_interrupted_row() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("nope"));
        jobs::register(spec_of("other"));
        let path = temp_path("start-again");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord.request("nope", None, None, false, false).unwrap();
        rig.coord
            .request("other", None, None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        again.coord.tick();
        assert_eq!(interrupted_of(&again.coord).len(), 2);
        jobs::register(spec_of("nope").with_build(build_value(json!("ok"))));
        again
            .coord
            .request("nope", None, None, false, false)
            .unwrap();
        assert_eq!(kinds_of(&interrupted_of(&again.coord)), vec!["other"]);
    }

    #[test]
    fn a_job_that_resumes_by_itself_is_no_longer_interrupted() {
        let path = temp_path("resumes");
        std::fs::write(
            &path,
            json!({"interrupted": [{"run_id": "a", "kind": "doctor_health"}]}).to_string(),
        )
        .unwrap();
        let again = Rig::new(Some(path.clone()), 0.1);
        assert_eq!(interrupted_of(&again.coord).len(), 1);
        again.push_task(doctor("running", "doctor:1", 0, 0));
        again.coord.tick();
        assert_eq!(interrupted_of(&again.coord).len(), 0);
        assert_eq!(interrupted_of(&Rig::new(Some(path), 0.1).coord).len(), 0);
    }

    #[test]
    fn not_ready_on_the_immediate_path_waits_in_line() {
        let rig = Rig::new(None, 0.1);
        let ready = Arc::new(Mutex::new(false));
        let flag = ready.clone();
        let start: Start = Box::new(move || {
            if !*flag.lock().unwrap() {
                return Err(StartError::NotReady);
            }
            Ok(json!("started"))
        });
        let out = rig
            .coord
            .request("doctor_health", Some(start), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        assert_eq!(out["position"], json!(1));
        assert_eq!(rows(&rig.coord.view(), "running").len(), 0);
        *ready.lock().unwrap() = true;
        rig.coord.tick();
        assert_eq!(
            kinds_of(&rows(&rig.coord.view(), "running")),
            vec!["doctor_health"]
        );
    }

    #[test]
    fn idle_tick_reads_sources_rarely() {
        let rig = Rig::new(None, 0.1);
        rig.coord.tick();
        assert_eq!(rig.reads(), 1);
        for _ in 0..5 {
            rig.add_now(3.0);
            rig.coord.tick();
        }
        assert_eq!(rig.reads(), 1);
        rig.add_now(30.0);
        rig.coord.tick();
        assert_eq!(rig.reads(), 2);
        rig.coord.touch();
        rig.add_now(3.0);
        rig.coord.tick();
        rig.add_now(3.0);
        rig.coord.tick();
        assert_eq!(rig.reads(), 4);
        rig.add_now(20.0);
        rig.coord.tick();
        assert_eq!(rig.reads(), 4);
    }

    #[test]
    fn tick_reads_sources_while_runs_wait_or_heavy_task_seen() {
        let rig = Rig::new(None, 0.9);
        rig.coord.tick();
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        let before = rig.reads();
        rig.add_now(3.0);
        rig.coord.tick();
        assert_eq!(rig.reads(), before + 1);

        let other = Rig::new(None, 0.1);
        other.push_task(doctor("running", "doctor:1", 0, 0));
        other.coord.tick();
        other.clear_tasks();
        other.add_now(3.0);
        other.coord.tick();
        other.add_now(3.0);
        other.coord.tick();
        assert_eq!(other.reads(), 2);
    }

    // ── maintenance notifications ──────────────────────────────────────

    #[test]
    fn a_run_that_waits_its_turn_says_so() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        let notices = rig.maintenance();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "Waiting its turn: Loudness scan");
        assert!(notices[0].1.contains("Number 1 in line"));
    }

    #[test]
    fn a_run_that_starts_at_once_sends_no_waiting_notice() {
        let rig = Rig::new(None, 0.1);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        assert!(rig.maintenance().is_empty());
    }

    #[test]
    fn a_queued_run_that_fails_to_start_says_why() {
        let rig = Rig::new(None, 0.9);
        rig.coord
            .request(
                "upgrade_run",
                Some(start_refused("nothing scanned")),
                None,
                false,
                false,
            )
            .unwrap();
        rig.set_used(0.1);
        rig.add_now(100.0);
        rig.coord.tick();
        let notices = rig.maintenance();
        let titles: Vec<String> = notices.iter().map(|(title, _)| title.clone()).collect();
        assert_eq!(titles.last().unwrap(), "Could not start: Library upgrade");
        assert!(notices.last().unwrap().1.contains("nothing scanned"));
    }

    #[test]
    fn runs_a_restart_stopped_are_announced_once_after_a_while() {
        let path = temp_path("announce");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        again.coord.tick();
        assert_eq!(
            kinds_of(&interrupted_of(&again.coord)),
            vec!["doctor_health", "loudness"]
        );
        assert!(again.maintenance().is_empty());
        again.add_now(61.0);
        again.coord.tick();
        again.add_now(61.0);
        again.coord.tick();
        let notices = again.maintenance();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].0,
            "Stopped by a restart: Doctor health check, Loudness scan"
        );
        let third = Rig::new(Some(again.path.clone().unwrap()), 0.1);
        drop(third);
    }

    #[test]
    fn a_run_that_resumed_by_itself_is_not_announced() {
        let path = temp_path("resumed-self");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord
            .request("upgrade_run", Some(start_null()), None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        again.set_tasks(vec![upgrade_task("running")]);
        again.add_now(61.0);
        again.coord.tick();
        assert!(again.maintenance().is_empty());
    }

    #[test]
    fn move_up_and_down() {
        let rig = Rig::new(None, 0.9);
        assert_eq!(
            rig.three_waiting(),
            vec!["doctor_health", "doctor_broken", "loudness"]
        );
        let waiting = rows(&rig.coord.view(), "waiting");
        let ids: std::collections::HashMap<String, String> = waiting
            .iter()
            .map(|row| {
                (
                    row["kind"].as_str().unwrap().to_string(),
                    row["run_id"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert!(rig.coord.move_to(&ids["loudness"], 1));
        assert_eq!(
            rig.waiting_kinds(),
            vec!["loudness", "doctor_health", "doctor_broken"]
        );
        assert!(rig.coord.move_to(&ids["loudness"], 3));
        assert_eq!(
            rig.waiting_kinds(),
            vec!["doctor_health", "doctor_broken", "loudness"]
        );
        assert!(rig.coord.move_to(&ids["doctor_health"], 99));
        assert_eq!(
            rig.waiting_kinds(),
            vec!["doctor_broken", "loudness", "doctor_health"]
        );
        assert!(rig.coord.move_to(&ids["doctor_health"], -4));
        assert_eq!(rig.waiting_kinds()[0], "doctor_health");
        let positions: Vec<i64> = rows(&rig.coord.view(), "waiting")
            .iter()
            .map(|row| row["position"].as_i64().unwrap())
            .collect();
        assert_eq!(positions, vec![1, 2, 3]);
    }

    #[test]
    fn move_unknown_or_started_run() {
        let rig = Rig::new(None, 0.9);
        let before = rig.three_waiting();
        assert!(!rig.coord.move_to("nope", 1));
        assert_eq!(rig.waiting_kinds(), before);
        let rig2 = Rig::new(None, 0.1);
        let out = rig2
            .coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        assert!(!rig2.coord.move_to(out["run_id"].as_str().unwrap(), 1));
    }

    #[test]
    fn paused_queue_starts_nothing_and_request_waits() {
        let rig = Rig::new(None, 0.1);
        rig.coord.set_paused(true);
        assert_eq!(rig.coord.view()["paused"], json!(true));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push(1);
            Ok(Value::Null)
        });
        let out = rig
            .coord
            .request("doctor_health", Some(start), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        assert_eq!(out["position"], json!(1));
        for _ in 0..3 {
            rig.add_now(100.0);
            rig.coord.tick();
        }
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(rig.waiting_kinds(), vec!["doctor_health"]);
        rig.coord.set_paused(false);
        assert_eq!(rig.coord.view()["paused"], json!(false));
        rig.add_now(100.0);
        rig.coord.tick();
        assert_eq!(*calls.lock().unwrap(), vec![1]);
    }

    #[test]
    fn pause_does_not_stop_a_running_job() {
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord.tick();
        rig.coord.set_paused(true);
        rig.coord.tick();
        assert_eq!(rig.coord.view()["paused"], json!(true));
        assert_eq!(rig.tasks.lock().unwrap()[0].state, "running");
    }

    #[test]
    fn pause_survives_restart() {
        let path = temp_path("pause");
        let rig = Rig::new(Some(path.clone()), 0.1);
        assert_eq!(rig.coord.view()["paused"], json!(false));
        rig.coord.set_paused(true);
        let again = Rig::new(Some(path), 0.1);
        assert_eq!(again.coord.view()["paused"], json!(true));
    }

    #[test]
    fn view_says_when_the_line_is_held_by_memory() {
        let rig = Rig::new(None, 0.9);
        assert_eq!(rig.coord.view()["held"], json!(false));
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(rig.coord.view()["held"], json!(true));
        let rig2 = Rig::new(None, 0.5);
        rig2.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig2.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(rig2.coord.view()["held"], json!(false));
    }

    // ── hand fixes, scheduled runs and dependency skips ────────────────

    fn hand_fix(kind: &str) -> JobSpec {
        spec_of(kind).with_hand_fix(true).with_unique(false)
    }

    #[test]
    fn hand_fix_goes_to_front_in_order() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(hand_fix("h1"));
        jobs::register(hand_fix("h2"));
        let rig = Rig::new(None, 0.9);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("h1", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("h2", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(
            rig.waiting_kinds(),
            vec!["h1", "h2", "doctor_health", "loudness"]
        );
    }

    #[test]
    fn hand_fix_is_never_merged_with_one_already_waiting() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(hand_fix("h1"));
        let rig = Rig::new(None, 0.9);
        let a = rig
            .coord
            .request("h1", Some(start_null()), None, false, false)
            .unwrap();
        let b = rig
            .coord
            .request("h1", Some(start_null()), None, false, false)
            .unwrap();
        assert_ne!(a["run_id"], b["run_id"]);
        assert_eq!(rig.waiting_kinds(), vec!["h1", "h1"]);
    }

    #[test]
    fn hand_fix_starts_at_once_when_nothing_runs() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(hand_fix("h1"));
        let rig = Rig::new(None, 0.1);
        let out = rig
            .coord
            .request("h1", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
    }

    #[test]
    fn scheduled_run_not_duplicated() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = built.clone();
        jobs::register(spec_of("sched").with_unique(false).with_build(Arc::new(
            move |options: &Value| {
                recorder.lock().unwrap().push(options.clone());
                Ok(start_null())
            },
        )));
        let rig = Rig::new(None, 0.9);
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord.request("sched", None, None, false, true).unwrap();
        rig.coord.request("sched", None, None, false, true).unwrap();
        assert_eq!(rig.waiting_kinds(), vec!["loudness", "sched"]);
        assert!(built.lock().unwrap().is_empty());
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("doctor_health", None, None, false, true)
            .unwrap();
        assert_eq!(
            rig.waiting_kinds(),
            vec!["loudness", "sched", "doctor_health"]
        );
    }

    #[test]
    fn scheduled_run_not_added_while_one_runs() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("sched").with_build(build_value(Value::Null)));
        let rig = Rig::new(None, 0.1);
        let out = rig
            .coord
            .request("sched", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        rig.coord.request("sched", None, None, false, true).unwrap();
        assert_eq!(rig.waiting_kinds().len(), 0);
    }

    #[test]
    fn queued_run_is_built_from_the_registry_when_its_turn_comes() {
        let _guard = jobs::RegistryGuard::hold();
        let calls = Arc::new(Mutex::new(Vec::<i64>::new()));
        let recorder = calls.clone();
        jobs::register(spec_of("lazy").with_build(Arc::new(move |options: &Value| {
            let n = options["n"].as_i64().unwrap();
            let recorder = recorder.clone();
            Ok(Box::new(move || {
                recorder.lock().unwrap().push(n);
                Ok(Value::Null)
            }))
        })));
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let out = rig
            .coord
            .request("lazy", None, Some(json!({"n": 7})), false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        assert!(calls.lock().unwrap().is_empty());
        rig.clear_tasks();
        rig.coord.tick();
        assert_eq!(*calls.lock().unwrap(), vec![7]);
    }

    #[test]
    fn immediate_start_builds_from_the_registry() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("lazy").with_build(Arc::new(|options: &Value| {
            let n = options["n"].as_i64().unwrap();
            Ok(Box::new(move || Ok(json!(n * 2))))
        })));
        let rig = Rig::new(None, 0.1);
        let out = rig
            .coord
            .request("lazy", None, Some(json!({"n": 4})), false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        assert_eq!(out["result"], json!(8));
    }

    #[test]
    fn cannot_rebuild_at_immediate_start_is_raised() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("nope"));
        let rig = Rig::new(None, 0.1);
        let err = rig
            .coord
            .request("nope", None, None, false, false)
            .unwrap_err();
        assert!(matches!(
            err,
            RequestError::Start(StartError::Refused { .. })
        ));
        let view = rig.coord.view();
        assert_eq!(rows(&view, "running").len(), 0);
        assert_eq!(rows(&view, "waiting").len(), 0);
    }

    #[test]
    fn cannot_rebuild_at_its_turn_is_interrupted_and_next_goes() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("nope"));
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord.request("nope", None, None, false, false).unwrap();
        let started = Arc::new(Mutex::new(Vec::new()));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("loudness");
            Ok(Value::Null)
        });
        rig.coord
            .request("loudness", Some(start), None, false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        let view = rig.coord.view();
        assert_eq!(rows(&view, "history").len(), 0);
        let stopped = interrupted_of(&rig.coord);
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0]["kind"], json!("nope"));
        assert_eq!(stopped[0]["state"], json!("interrupted"));
        assert!(
            stopped[0]["error"]
                .as_str()
                .unwrap()
                .contains("saved options")
        );
        assert_eq!(*started.lock().unwrap(), vec!["loudness"]);
        let titles: Vec<String> = rig
            .maintenance()
            .iter()
            .map(|(title, _)| title.clone())
            .collect();
        assert!(titles.contains(&"Could not start: Nope".to_string()));
    }

    #[test]
    fn waiting_answer_names_the_job_ahead() {
        let rig = Rig::new(None, 0.5);
        let first = rig
            .coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(first["state"], json!("running"));
        let second = rig
            .coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(second["ahead_title"], json!("Doctor health check"));
        let third = rig
            .coord
            .request("doctor_broken", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(third["ahead_title"], json!("Loudness scan"));
        let paused = Rig::new(None, 0.1);
        paused.coord.set_paused(true);
        let alone = paused
            .coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(alone["ahead_title"], Value::Null);
    }

    /// `_three_with_formats_running`: Doctor formats runs, loudness and the
    /// conversion wait, then its task turns up and the run joins it.
    fn three_with_formats_running(rig: &Rig, started: &Arc<Mutex<Vec<String>>>) {
        let out = rig
            .coord
            .request("doctor_formats", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("loudness".into());
            Ok(Value::Null)
        });
        rig.coord
            .request("loudness", Some(start), None, false, false)
            .unwrap();
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("doctor_convert".into());
            Ok(Value::Null)
        });
        rig.coord
            .request("doctor_convert", Some(start), None, false, false)
            .unwrap();
        rig.set_tasks(vec![formats_task("running")]);
        rig.coord.tick();
    }

    #[test]
    fn failed_prereq_skips_dependents_only() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(with_after("doctor_convert", &["doctor_formats"]));
        let rig = Rig::new(None, 0.5);
        let started = Arc::new(Mutex::new(Vec::new()));
        three_with_formats_running(&rig, &started);
        rig.set_tasks(vec![formats_task("failed")]);
        rig.coord.tick();
        let history = history_of(&rig.coord);
        let by_kind = |kind: &str| {
            history
                .iter()
                .find(|row| row["kind"] == json!(kind))
                .cloned()
                .unwrap()
        };
        assert_eq!(by_kind("doctor_formats")["state"], json!("failed"));
        assert_eq!(by_kind("doctor_convert")["state"], json!("skipped"));
        assert_eq!(
            by_kind("doctor_convert")["error"],
            json!("Find formats to convert failed")
        );
        assert_eq!(
            by_kind("doctor_convert")["cause_kind"],
            json!("doctor_formats")
        );
        assert_eq!(by_kind("doctor_convert")["cause_state"], json!("failed"));
        assert_eq!(*started.lock().unwrap(), vec!["loudness"]);
        assert_eq!(rig.waiting_kinds().len(), 0);
        let titles: Vec<String> = rig
            .maintenance()
            .iter()
            .map(|(title, _)| title.clone())
            .collect();
        assert!(titles.contains(&"Skipped: Convert to MP3".to_string()));
    }

    #[test]
    fn stopped_prereq_also_skips() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(with_after("doctor_convert", &["doctor_formats"]));
        let rig = Rig::new(None, 0.5);
        let started = Arc::new(Mutex::new(Vec::new()));
        three_with_formats_running(&rig, &started);
        rig.set_tasks(vec![formats_task("stopped")]);
        rig.coord.tick();
        let history = history_of(&rig.coord);
        let convert = history
            .iter()
            .find(|row| row["kind"] == json!("doctor_convert"))
            .cloned()
            .unwrap();
        assert_eq!(convert["state"], json!("skipped"));
        assert_eq!(convert["error"], json!("Find formats to convert stopped"));
        assert_eq!(convert["cause_kind"], json!("doctor_formats"));
        assert_eq!(convert["cause_state"], json!("stopped"));
        assert_eq!(*started.lock().unwrap(), vec!["loudness"]);
    }

    #[test]
    fn done_prereq_skips_nothing() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(with_after("doctor_convert", &["doctor_formats"]));
        let rig = Rig::new(None, 0.5);
        let started = Arc::new(Mutex::new(Vec::new()));
        three_with_formats_running(&rig, &started);
        rig.set_tasks(vec![formats_task("done")]);
        rig.coord.tick();
        assert_eq!(*started.lock().unwrap(), vec!["loudness"]);
        assert_eq!(rig.waiting_kinds(), vec!["doctor_convert"]);
    }

    #[test]
    fn dependent_queued_before_prereq_not_skipped() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(with_after("doctor_convert", &["doctor_formats"]));
        let rig = Rig::new(None, 0.9);
        let started = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("doctor_convert".into());
            Ok(Value::Null)
        });
        rig.coord
            .request("doctor_convert", Some(start), None, false, false)
            .unwrap();
        let formats = rig
            .coord
            .request(
                "doctor_formats",
                Some(start_refused("no library")),
                None,
                false,
                false,
            )
            .unwrap();
        rig.coord.move_to(formats["run_id"].as_str().unwrap(), 1);
        assert_eq!(
            rig.waiting_kinds(),
            vec!["doctor_formats", "doctor_convert"]
        );
        rig.set_used(0.1);
        rig.add_now(100.0);
        rig.coord.tick();
        let history = history_of(&rig.coord);
        assert_eq!(kinds_of(&history), vec!["doctor_formats"]);
        assert_eq!(history[0]["state"], json!("failed"));
        assert_eq!(*started.lock().unwrap(), vec!["doctor_convert"]);
    }

    // ── the queue carries on after a restart ───────────────────────────

    /// `_recording_specs`: register kinds whose build and start are
    /// recorded.
    fn recording_specs(
        kinds: &[&str],
        built: &Arc<Mutex<Vec<String>>>,
        started: &Arc<Mutex<Vec<String>>>,
    ) {
        for kind in kinds {
            let b = built.clone();
            let s = started.clone();
            let kind_owned = (*kind).to_string();
            jobs::register(spec_of(kind).with_build(Arc::new(move |_options: &Value| {
                let kind = kind_owned.clone();
                b.lock().unwrap().push(kind.clone());
                let s = s.clone();
                Ok(Box::new(move || {
                    s.lock().unwrap().push(kind.clone());
                    Ok(Value::Null)
                }))
            })));
        }
    }

    #[test]
    fn queue_order_survives_restart_and_starts_by_itself() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Mutex::new(Vec::new()));
        recording_specs(&["a", "b", "c"], &built, &started);
        let path = temp_path("queue-order");
        let rig = Rig::new(Some(path.clone()), 0.1);
        assert_eq!(
            rig.coord
                .request("a", Some(start_null()), None, false, false)
                .unwrap()["state"],
            json!("running")
        );
        rig.coord.request("b", None, None, false, false).unwrap();
        rig.coord.request("c", None, None, false, false).unwrap();
        let again = Rig::new(Some(path), 0.1);
        let view = again.coord.view();
        assert_eq!(rows(&view, "running").len(), 0);
        assert_eq!(kinds_of(&rows(&view, "waiting")), vec!["a", "b", "c"]);
        assert_eq!(rows(&view, "waiting")[0]["resumed"], json!(true));
        assert_eq!(rows(&view, "waiting")[0]["state"], json!("waiting"));
        assert!(rows(&view, "waiting")[1].get("resumed").is_none());
        again.coord.tick();
        assert!(built.lock().unwrap().is_empty());
        again.add_now(30.0);
        again.coord.tick();
        assert_eq!(*built.lock().unwrap(), vec!["a"]);
        assert_eq!(*started.lock().unwrap(), vec!["a"]);
        for (kind, after) in [("a", "b"), ("b", "c")] {
            again.set_tasks(vec![task_for(kind, "running")]);
            again.coord.tick();
            assert_eq!(started.lock().unwrap().last().unwrap(), kind);
            again.set_tasks(vec![task_for(kind, "done")]);
            again.coord.tick();
            assert_eq!(started.lock().unwrap().last().unwrap(), after);
        }
        assert_eq!(*built.lock().unwrap(), vec!["a", "b", "c"]);
        assert_eq!(again.waiting_kinds().len(), 0);
    }

    #[test]
    fn self_resumed_job_is_adopted_not_doubled() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::new()));
        let recorder = built.clone();
        jobs::register(jobs::get("upgrade_run").unwrap().with_build(Arc::new(
            move |_options: &Value| {
                recorder.lock().unwrap().push(1);
                Ok(start_null())
            },
        )));
        let path = temp_path("self-resumed");
        let rig = Rig::new(Some(path.clone()), 0.1);
        assert_eq!(
            rig.coord
                .request("upgrade_run", Some(start_null()), None, false, false)
                .unwrap()["state"],
            json!("running")
        );
        let started = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("loudness".into());
            Ok(Value::Null)
        });
        rig.coord
            .request("loudness", Some(start), None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        again.set_tasks(vec![upgrade_task("running")]);
        again.coord.tick();
        assert!(built.lock().unwrap().is_empty());
        assert_eq!(
            kinds_of(&rows(&again.coord.view(), "running")),
            vec!["upgrade_run"]
        );
        assert_eq!(again.waiting_kinds(), vec!["loudness"]);
        assert!(started.lock().unwrap().is_empty());
        again.set_tasks(vec![upgrade_task("done")]);
        again.coord.tick();
        assert_eq!(history_of(&again.coord)[0]["kind"], json!("upgrade_run"));
        assert_eq!(history_of(&again.coord)[0]["state"], json!("done"));
    }

    #[test]
    fn self_resumed_job_behind_others_is_adopted() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Mutex::new(Vec::new()));
        recording_specs(&["a"], &built, &started);
        let path = temp_path("self-resumed-behind");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord.request("a", None, None, false, false).unwrap();
        rig.coord
            .request("upgrade_run", None, None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        again.set_tasks(vec![upgrade_task("running")]);
        again.coord.tick();
        assert_eq!(
            kinds_of(&rows(&again.coord.view(), "running")),
            vec!["upgrade_run"]
        );
        assert_eq!(again.waiting_kinds(), vec!["a"]);
        assert!(built.lock().unwrap().is_empty());
    }

    #[test]
    fn unbuildable_run_becomes_interrupted() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Mutex::new(Vec::new()));
        recording_specs(&["b"], &built, &started);
        jobs::register(spec_of("nope"));
        let path = temp_path("unbuildable");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord
            .request("nope", Some(start_null()), None, false, false)
            .unwrap();
        rig.coord
            .request("b", Some(start_null()), None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        again.coord.tick();
        let view = again.coord.view();
        assert_eq!(kinds_of(&rows(&view, "interrupted")), vec!["nope"]);
        assert_eq!(rows(&view, "interrupted")[0]["state"], json!("interrupted"));
        assert_eq!(rows(&view, "history").len(), 0);
        assert_eq!(*started.lock().unwrap(), vec!["b"]);
        again.add_now(61.0);
        again.coord.tick();
        let titles: Vec<String> = again
            .maintenance()
            .iter()
            .map(|(title, _)| title.clone())
            .collect();
        assert_eq!(titles, vec!["Stopped by a restart: Nope"]);
    }

    #[test]
    fn old_file_loads() {
        let path = temp_path("old-file");
        let run = |run_id: &str, kind: &str, state: &str| {
            json!({
                "run_id": run_id,
                "kind": kind,
                "options": {},
                "state": state,
                "requested_at": "2026-12-01T10:00:00+00:00",
                "started_at": null,
                "finished_at": null,
                "error": null,
            })
        };
        std::fs::write(
            &path,
            json!({
                "running": [run("r1", "doctor_health", "running")],
                "waiting": [run("w1", "loudness", "waiting"), run("w2", "gone_kind", "waiting")],
                "interrupted": [],
                "history": [],
            })
            .to_string(),
        )
        .unwrap();
        let rig = Rig::new(Some(path), 0.9);
        let view = rig.coord.view();
        assert_eq!(view["paused"], json!(false));
        assert_eq!(run_ids(&rows(&view, "waiting")), vec!["r1", "w1"]);
        assert_eq!(rows(&view, "waiting")[0]["resumed"], json!(true));
        assert_eq!(rows(&view, "waiting")[0]["state"], json!("waiting"));
        let seqs: Vec<i64> = rows(&view, "waiting")
            .iter()
            .map(|row| row["seq"].as_i64().unwrap())
            .collect();
        assert_eq!(seqs, vec![1, 2]);
        assert_eq!(run_ids(&rows(&view, "interrupted")), vec!["w2"]);
        assert_eq!(rows(&view, "interrupted")[0]["state"], json!("interrupted"));
        rig.coord
            .request("doctor_broken", Some(start_null()), None, false, false)
            .unwrap();
        let waiting = rows(&rig.coord.view(), "waiting");
        assert_eq!(waiting.last().unwrap()["seq"], json!(3));
    }

    #[test]
    fn seq_counter_carries_on_after_restart() {
        let path = temp_path("seq");
        let rig = Rig::new(Some(path.clone()), 0.9);
        for kind in ["doctor_health", "loudness"] {
            rig.coord
                .request(kind, Some(start_null()), None, false, false)
                .unwrap();
        }
        let seqs: Vec<i64> = rows(&rig.coord.view(), "waiting")
            .iter()
            .map(|row| row["seq"].as_i64().unwrap())
            .collect();
        let again = Rig::new(Some(path), 0.9);
        again
            .coord
            .request("doctor_broken", Some(start_null()), None, false, false)
            .unwrap();
        let last = rows(&again.coord.view(), "waiting");
        assert_eq!(
            last.last().unwrap()["seq"].as_i64().unwrap(),
            seqs.iter().copied().max().unwrap() + 1
        );
    }

    /// `_upgrade_was_running`: an upgrade run started, a loudness run
    /// waiting, then a reload.
    fn upgrade_was_running(path: &Path, built: &Arc<Mutex<Vec<i64>>>) -> Rig {
        let recorder = built.clone();
        jobs::register(jobs::get("upgrade_run").unwrap().with_build(Arc::new(
            move |_options: &Value| {
                recorder.lock().unwrap().push(1);
                Ok(start_null())
            },
        )));
        let rig = Rig::new(Some(path.to_path_buf()), 0.1);
        assert_eq!(
            rig.coord
                .request("upgrade_run", Some(start_null()), None, false, false)
                .unwrap()["state"],
            json!("running")
        );
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        Rig::new(Some(path.to_path_buf()), 0.1)
    }

    #[test]
    fn resumed_run_waits_for_its_job_to_come_back() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::new()));
        let path = temp_path("resume-waits");
        let again = upgrade_was_running(&path, &built);
        again.coord.tick();
        assert!(built.lock().unwrap().is_empty());
        assert_eq!(rows(&again.coord.view(), "running").len(), 0);
        again.add_now(10.0);
        again.set_tasks(vec![upgrade_task("running")]);
        again.coord.tick();
        assert!(built.lock().unwrap().is_empty());
        assert_eq!(
            kinds_of(&rows(&again.coord.view(), "running")),
            vec!["upgrade_run"]
        );
        again.add_now(60.0);
        again.coord.tick();
        assert!(built.lock().unwrap().is_empty());
        assert_eq!(again.waiting_kinds(), vec!["loudness"]);
    }

    #[test]
    fn resumed_run_starts_once_when_its_job_does_not_come_back() {
        let _guard = jobs::RegistryGuard::hold();
        let built = Arc::new(Mutex::new(Vec::new()));
        let path = temp_path("resume-starts");
        let again = upgrade_was_running(&path, &built);
        again.coord.tick();
        again.add_now(29.0);
        again.coord.tick();
        assert!(built.lock().unwrap().is_empty());
        again.add_now(1.0);
        again.coord.tick();
        assert_eq!(*built.lock().unwrap(), vec![1]);
        assert_eq!(
            kinds_of(&rows(&again.coord.view(), "running")),
            vec!["upgrade_run"]
        );
        again.add_now(5.0);
        again.coord.tick();
        assert_eq!(*built.lock().unwrap(), vec![1]);
        assert_eq!(again.waiting_kinds(), vec!["loudness"]);
    }

    // ── on_drop and merge ──────────────────────────────────────────────

    #[test]
    fn a_removed_run_is_dropped() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_build(build_value(Value::Null))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone())
                })),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let out = rig
            .coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        assert_eq!(out["state"], json!("waiting"));
        assert!(rig.coord.remove(out["run_id"].as_str().unwrap()));
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]})]);
    }

    #[test]
    fn a_run_that_fails_at_its_turn_is_dropped() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_build(Arc::new(|_options: &Value| Ok(start_refused("slskd_off"))))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone());
                })),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]})]);
    }

    #[test]
    fn a_run_that_cannot_be_built_is_dropped() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_build(Arc::new(|_options: &Value| Err(CannotRebuild::new("gone"))))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone());
                })),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]})]);
    }

    #[test]
    fn a_skipped_dependent_is_dropped() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_after(vec!["doctor_formats".into()])
                .with_build(build_value(Value::Null))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone());
                })),
        );
        let rig = Rig::new(None, 0.1);
        let out = rig
            .coord
            .request("doctor_formats", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        rig.coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.set_tasks(vec![formats_task("running")]);
        rig.coord.tick();
        rig.set_tasks(vec![formats_task("failed")]);
        rig.coord.tick();
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]})]);
    }

    #[test]
    fn an_immediate_start_that_fails_is_dropped() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_build(Arc::new(|_options: &Value| Ok(start_refused("refused"))))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone());
                })),
        );
        let rig = Rig::new(None, 0.1);
        let err = rig
            .coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap_err();
        assert!(matches!(
            err,
            RequestError::Start(StartError::Refused { .. })
        ));
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]})]);
    }

    #[test]
    fn a_run_that_starts_is_not_dropped() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_build(build_value(Value::Null))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone())
                })),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        assert!(dropped.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failing_on_drop_is_only_logged() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(
            spec_of("dropme")
                .with_build(build_value(Value::Null))
                .with_on_drop(Arc::new(|_options: &Value| panic!("disk"))),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let out = rig
            .coord
            .request("dropme", None, None, false, false)
            .unwrap();
        assert!(rig.coord.remove(out["run_id"].as_str().unwrap()));
    }

    #[test]
    fn a_second_request_merges_its_options_into_the_waiting_run() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(
            spec_of("merged")
                .with_build(build_value(Value::Null))
                .with_merge(Arc::new(|old: &Value, new: &Value| {
                    let mut files: Vec<Value> = old
                        .get("files")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if let Some(more) = new.get("files").and_then(Value::as_array) {
                        files.extend(more.iter().cloned());
                    }
                    json!({"files": files})
                })),
        );
        let path = temp_path("merge");
        let rig = Rig::new(Some(path.clone()), 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let first = rig
            .coord
            .request("merged", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        let second = rig
            .coord
            .request("merged", None, Some(json!({"files": ["b"]})), false, false)
            .unwrap();
        assert_eq!(first["run_id"], second["run_id"]);
        let waiting = rows(&rig.coord.view(), "waiting");
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0]["options"], json!({"files": ["a", "b"]}));
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["waiting"][0]["options"], json!({"files": ["a", "b"]}));
    }

    #[test]
    fn a_scheduled_request_merges_nothing() {
        let _guard = jobs::RegistryGuard::hold();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorder = calls.clone();
        jobs::register(
            spec_of("merged")
                .with_build(build_value(Value::Null))
                .with_merge(Arc::new(move |old: &Value, _new: &Value| {
                    recorder.lock().unwrap().push(1);
                    old.clone()
                })),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("merged", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.coord
            .request("merged", None, Some(json!({"files": ["b"]})), false, true)
            .unwrap();
        assert!(calls.lock().unwrap().is_empty());
    }

    // ── "stopped by a restart" rows let go too ─────────────────────────

    #[test]
    fn a_new_request_lets_go_of_the_interrupted_row_it_replaces() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_build(build_value(Value::Null))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone())
                })),
        );
        let path = temp_path("lets-go");
        std::fs::write(
            &path,
            json!({
                "interrupted": [
                    {"run_id": "old", "kind": "dropme", "options": {"files": ["a"]}}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let rig = Rig::new(Some(path), 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("dropme", None, Some(json!({"files": ["b"]})), false, false)
            .unwrap();
        assert_eq!(interrupted_of(&rig.coord).len(), 0);
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]})]);
    }

    #[test]
    fn an_interrupted_row_replaced_by_a_newer_one_is_let_go() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("dropme")
                .with_unique(false)
                .with_build(Arc::new(|_options: &Value| Err(CannotRebuild::new("gone"))))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone());
                })),
        );
        let rig = Rig::new(None, 0.1);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        let first = rig
            .coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.coord
            .request("dropme", None, Some(json!({"files": ["a"]})), false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        let rows = interrupted_of(&rig.coord);
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0]["run_id"], first["run_id"]);
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"files": ["a"]}); 3]);
    }

    #[test]
    fn rows_of_a_kind_that_is_not_unique_are_kept_per_run() {
        let _guard = jobs::RegistryGuard::hold();
        let dropped = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorder = dropped.clone();
        jobs::register(
            spec_of("many")
                .with_unique(false)
                .with_build(Arc::new(|_options: &Value| Err(CannotRebuild::new("gone"))))
                .with_slot(Arc::new(|options: &Value| {
                    options.get("file").cloned().unwrap_or(Value::Null)
                }))
                .with_on_drop(Arc::new(move |options: &Value| {
                    recorder.lock().unwrap().push(options.clone());
                })),
        );
        let rig = Rig::new(None, 0.1);
        for name in ["a", "b"] {
            rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
            rig.coord
                .request("many", None, Some(json!({"file": name})), false, false)
                .unwrap();
            rig.clear_tasks();
            rig.coord.tick();
        }
        let mut files: Vec<String> = interrupted_of(&rig.coord)
            .iter()
            .map(|row| row["options"]["file"].as_str().unwrap().to_string())
            .collect();
        files.sort();
        assert_eq!(files, vec!["a", "b"]);
        dropped.lock().unwrap().clear();
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("many", None, Some(json!({"file": "a"})), false, false)
            .unwrap();
        let remaining: Vec<String> = interrupted_of(&rig.coord)
            .iter()
            .map(|row| row["options"]["file"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(remaining, vec!["b"]);
        assert_eq!(*dropped.lock().unwrap(), vec![json!({"file": "a"})]);
    }

    // ── quick jobs, build errors, the saved file ───────────────────────

    #[test]
    fn a_quick_job_that_ends_between_ticks_is_finished_at_once() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("failed", "doctor:old", 0, 0)]);
        let quick_rig = doctor("done", "doctor:new", 0, 0);
        let tasks = rig.tasks.clone();
        let quick: Start = Box::new(move || {
            *tasks.lock().unwrap() = vec![quick_rig.clone()];
            Ok(Value::Null)
        });
        let started = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("loudness".into());
            Ok(Value::Null)
        });
        rig.coord
            .request("doctor_health", Some(quick), None, false, false)
            .unwrap();
        rig.coord
            .request("loudness", Some(start), None, false, false)
            .unwrap();
        rig.add_now(3.0);
        rig.coord.tick();
        let health = history_of(&rig.coord)
            .into_iter()
            .find(|row| row["kind"] == json!("doctor_health"))
            .unwrap();
        assert_eq!(health["state"], json!("done"));
        assert_eq!(*started.lock().unwrap(), vec!["loudness"]);
    }

    #[test]
    fn a_quick_job_keeps_its_real_end_state() {
        let rig = Rig::new(None, 0.5);
        let tasks = rig.tasks.clone();
        let quick: Start = Box::new(move || {
            let mut task = doctor("failed", "doctor:new", 0, 0);
            task.error = "boom".into();
            *tasks.lock().unwrap() = vec![task];
            Ok(Value::Null)
        });
        rig.coord
            .request("doctor_health", Some(quick), None, false, false)
            .unwrap();
        rig.add_now(3.0);
        rig.coord.tick();
        let history = history_of(&rig.coord);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["state"], json!("failed"));
        assert_eq!(history[0]["error"], json!("boom"));
    }

    #[test]
    fn an_older_finished_task_is_not_taken_for_the_run() {
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("failed", "doctor:old", 0, 0)]);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.add_now(3.0);
        rig.coord.tick();
        let view = rig.coord.view();
        assert_eq!(rows(&view, "history").len(), 0);
        assert_eq!(kinds_of(&rows(&view, "running")), vec!["doctor_health"]);
        rig.add_now(30.0);
        rig.coord.tick();
        assert_eq!(history_of(&rig.coord)[0]["state"], json!("done"));
    }

    #[test]
    fn a_quick_failed_prereq_still_skips_its_dependent() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(with_after("doctor_convert", &["doctor_formats"]));
        let rig = Rig::new(None, 0.5);
        let started = Arc::new(Mutex::new(Vec::<String>::new()));
        let tasks = rig.tasks.clone();
        let quick: Start = Box::new(move || {
            *tasks.lock().unwrap() = vec![formats_task("failed")];
            Ok(Value::Null)
        });
        let out = rig
            .coord
            .request("doctor_formats", Some(quick), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        let recorded = started.clone();
        let start: Start = Box::new(move || {
            recorded.lock().unwrap().push("doctor_convert".into());
            Ok(Value::Null)
        });
        rig.coord
            .request("doctor_convert", Some(start), None, false, false)
            .unwrap();
        rig.add_now(3.0);
        rig.coord.tick();
        let history = history_of(&rig.coord);
        let by_kind = |kind: &str| {
            history
                .iter()
                .find(|row| row["kind"] == json!(kind))
                .cloned()
                .unwrap()
        };
        assert_eq!(by_kind("doctor_formats")["state"], json!("failed"));
        assert_eq!(by_kind("doctor_convert")["state"], json!("skipped"));
        assert!(started.lock().unwrap().is_empty());
    }

    #[test]
    fn view_lists_a_started_run_before_its_task_is_seen() {
        let rig = Rig::new(None, 0.5);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        let running = rows(&rig.coord.view(), "running");
        assert_eq!(running.len(), 1);
        assert_eq!(running[0]["kind"], json!("doctor_health"));
        assert_eq!(running[0]["task_key"], Value::Null);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord.tick();
        let running = rows(&rig.coord.view(), "running");
        assert_eq!(running[0]["task_key"], json!("doctor:1"));
    }

    #[test]
    fn a_key_error_inside_a_start_is_a_failure_not_a_stop() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("boom").with_build(Arc::new(|_options: &Value| {
            Ok(start_refused("inside the job"))
        })));
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord.request("boom", None, None, false, false).unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        let view = rig.coord.view();
        assert_eq!(rows(&view, "interrupted").len(), 0);
        assert_eq!(history_of(&rig.coord)[0]["kind"], json!("boom"));
        assert_eq!(history_of(&rig.coord)[0]["state"], json!("failed"));
    }

    #[test]
    fn a_loaded_run_that_started_once_is_not_called_stopped_by_restart() {
        let _guard = jobs::RegistryGuard::hold();
        let path = temp_path("loaded-once");
        let tries = Arc::new(Mutex::new(Vec::new()));
        let recorder = tries.clone();
        jobs::register(
            spec_of("late").with_build(Arc::new(move |_options: &Value| {
                let mut tries = recorder.lock().unwrap();
                tries.push(1);
                if tries.len() == 1 {
                    return Ok(start_not_ready());
                }
                Err(CannotRebuild::new("gone now"))
            })),
        );
        let first = Rig::new(Some(path.clone()), 0.9);
        first
            .coord
            .request("late", None, None, false, false)
            .unwrap();
        let rig = Rig::new(Some(path), 0.1);
        rig.add_now(31.0);
        rig.coord.tick();
        assert_eq!(rig.waiting_kinds(), vec!["late"]);
        rig.coord.inner.lock().unwrap().starts.clear();
        rig.add_now(3.0);
        rig.coord.tick();
        let rows = interrupted_of(&rig.coord);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["kind"], json!("late"));
        rig.add_now(200.0);
        rig.coord.tick();
        let titles: Vec<String> = rig
            .maintenance()
            .iter()
            .map(|(title, _)| title.clone())
            .collect();
        assert!(titles.contains(&"Could not start: Late".to_string()));
        assert!(
            !titles
                .iter()
                .any(|title| title.starts_with("Stopped by a restart"))
        );
    }

    #[test]
    fn a_saved_run_with_bad_options_still_loads() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(
            spec_of("replace_audio")
                .with_unique(false)
                .with_slot(Arc::new(|options: &Value| {
                    options.get("file").cloned().unwrap_or(Value::Null)
                })),
        );
        let path = temp_path("bad-options");
        std::fs::write(
            &path,
            json!({
                "waiting": [
                    {"run_id": "a", "kind": "replace_audio", "options": "x"},
                    {"run_id": "b", "kind": "doctor_health", "options": [1]},
                    {"run_id": "c", "kind": "loudness"}
                ],
                "interrupted": [
                    {"run_id": "d", "kind": "replace_audio", "options": 5}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let rig = Rig::new(Some(path.clone()), 0.1);
        let view = rig.coord.view();
        assert_eq!(run_ids(&rows(&view, "waiting")), vec!["a", "b", "c"]);
        assert!(
            rows(&view, "waiting")
                .iter()
                .all(|row| row["options"] == json!({}))
        );
        assert_eq!(run_ids(&rows(&view, "interrupted")), vec!["d"]);
        assert_eq!(rig.coord.inner.lock().unwrap().path, Some(path));
    }

    #[test]
    fn a_refused_start_keeps_a_readable_reason_and_its_code() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(spec_of("coded").with_build(Arc::new(|_options: &Value| {
            Ok(Box::new(|| {
                Err(StartError::Refused {
                    text: "formats_none".into(),
                    code: Some("formats_none".into()),
                })
            }))
        })));
        jobs::register(spec_of("worded").with_build(Arc::new(|_options: &Value| {
            Ok(Box::new(|| {
                Err(StartError::Refused {
                    text: "An analysis is already running".into(),
                    code: None,
                })
            }))
        })));
        let rig = Rig::new(None, 0.5);
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord
            .request("coded", None, None, false, false)
            .unwrap();
        rig.coord
            .request("worded", None, None, false, false)
            .unwrap();
        rig.clear_tasks();
        rig.coord.tick();
        let history = history_of(&rig.coord);
        let by_kind = |kind: &str| {
            history
                .iter()
                .find(|row| row["kind"] == json!(kind))
                .cloned()
                .unwrap()
        };
        assert_eq!(by_kind("coded")["state"], json!("failed"));
        assert_eq!(by_kind("coded")["error"], json!("formats_none"));
        assert_eq!(by_kind("coded")["error_code"], json!("formats_none"));
        assert_eq!(
            by_kind("worded")["error"],
            json!("An analysis is already running")
        );
        assert!(by_kind("worded").get("error_code").is_none());
    }

    // ── matching only what is surely the run's own task ────────────────

    #[test]
    fn a_source_that_failed_at_the_start_does_not_make_an_old_task_match() {
        let old = doctor("failed", "doctor:old", 0, 0);
        let broken = Arc::new(Mutex::new(true));
        let sources: Sources = {
            let broken = broken.clone();
            Arc::new(move || {
                if *broken.lock().unwrap() {
                    TaskList {
                        tasks: Vec::new(),
                        failed_kinds: BTreeSet::from(["doctor".to_string()]),
                    }
                } else {
                    TaskList {
                        tasks: vec![old.clone()],
                        failed_kinds: BTreeSet::new(),
                    }
                }
            })
        };
        let now = Arc::new(Mutex::new(1000.0_f64));
        let clock = now.clone();
        let coord = Coordinator::new(sources, Arc::new(|| json!({"memory_budget_gb": 1})))
            .with_read(Arc::new(|| MemoryReading {
                used: Some((0.5 * GB) as i64),
                limit: None,
                machine: None,
                source: MemorySource::Unknown,
            }))
            .with_clock(Arc::new(move || *clock.lock().unwrap()))
            .with_emit(Arc::new(|_: &str, _: &str, _: &str| {}));
        let out = coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        assert_eq!(out["state"], json!("running"));
        *broken.lock().unwrap() = false;
        *now.lock().unwrap() += 3.0;
        coord.tick();
        // The old failed check is not taken for this run: it waits the grace.
        assert_eq!(rows(&coord.view(), "history").len(), 0);
        *now.lock().unwrap() += 30.0;
        coord.tick();
        assert_eq!(rows(&coord.view(), "history")[0]["state"], json!("done"));
    }

    #[test]
    fn the_failed_sources_survive_the_cached_reading() {
        let coord = Coordinator::new(
            Arc::new(|| TaskList {
                tasks: Vec::new(),
                failed_kinds: BTreeSet::from(["doctor".to_string()]),
            }),
            Arc::new(|| json!({"memory_budget_gb": 1})),
        )
        .with_read(Arc::new(|| MemoryReading {
            used: Some((0.5 * GB) as i64),
            limit: None,
            machine: None,
            source: MemorySource::Unknown,
        }))
        .with_clock(Arc::new(|| 1000.0))
        .with_emit(Arc::new(|_: &str, _: &str, _: &str| {}));
        coord.refresh(true);
        coord
            .request("doctor_health", Some(start_null()), None, true, false)
            .unwrap();
        let inner = coord.inner.lock().unwrap();
        let live = inner.live.values().next().unwrap();
        assert!(live.blind);
    }

    #[test]
    fn a_quick_upgrade_run_never_takes_the_scans_task() {
        let rig = Rig::new(None, 0.5);
        let tasks = rig.tasks.clone();
        let quick: Start = Box::new(move || {
            // A scan's task turns up (finished) before the run's own does.
            *tasks.lock().unwrap() = vec![Task {
                key: "upgrade:8:scan".into(),
                kind: "upgrade".into(),
                title: "Library upgrade scan".into(),
                state: "done".into(),
                ..Default::default()
            }];
            Ok(Value::Null)
        });
        rig.coord
            .request("upgrade_run", Some(quick), None, false, false)
            .unwrap();
        rig.add_now(3.0);
        rig.coord.tick();
        assert_eq!(history_of(&rig.coord).len(), 0);
        let running = rows(&rig.coord.view(), "running");
        assert_eq!(running.len(), 1);
        assert!(running[0]["task_key"].is_null());
        rig.push_task(upgrade_task("failed")); // upgrade:7:run
        rig.add_now(3.0);
        rig.coord.tick();
        assert_eq!(history_of(&rig.coord)[0]["state"], json!("failed"));
    }

    #[test]
    fn an_upgrade_scan_never_takes_the_runs_task() {
        let rig = Rig::new(None, 0.5);
        let tasks = rig.tasks.clone();
        let quick: Start = Box::new(move || {
            *tasks.lock().unwrap() = vec![upgrade_task("done")]; // upgrade:7:run
            Ok(Value::Null)
        });
        rig.coord
            .request("upgrade_scan", Some(quick), None, false, false)
            .unwrap();
        rig.add_now(3.0);
        rig.coord.tick();
        assert_eq!(history_of(&rig.coord).len(), 0);
    }

    // ── What Focus asks ────────────────────────────────────────────────

    #[test]
    fn idle_counts_waiting_running_and_heavy_tasks() {
        let rig = Rig::new(None, 0.9); // held: nothing starts
        assert!(!rig.coord.idle()); // nothing read yet
        rig.coord.tick();
        assert!(rig.coord.idle());
        let out = rig
            .coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        assert!(!rig.coord.idle());
        assert!(!rig.coord.working());
        rig.coord.remove(out["run_id"].as_str().unwrap());
        assert!(rig.coord.idle());
        // A heavy job without a run of its own counts too.
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.add_now(100.0);
        rig.coord.tick();
        assert!(!rig.coord.idle());
        assert!(rig.coord.working());
    }

    #[test]
    fn a_started_job_is_working_before_its_task_is_seen() {
        let rig = Rig::new(None, 0.1);
        rig.coord.tick();
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        assert!(rig.coord.working());
        assert!(!rig.coord.idle());
    }

    #[test]
    fn not_idle_while_a_resumed_run_waits_for_its_task() {
        let path = temp_path("resumed-waits");
        let rig = Rig::new(Some(path.clone()), 0.1);
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        let again = Rig::new(Some(path), 0.1);
        for _ in 0..10 {
            // up to 30 s after the restart
            again.coord.tick();
            assert!(!again.coord.idle());
            again.add_now(2.9);
        }
    }

    #[test]
    fn take_ended_gives_each_end_once() {
        let rig = Rig::new(None, 0.1);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        rig.set_tasks(vec![doctor("running", "doctor:1", 0, 0)]);
        rig.coord.tick();
        assert!(rig.coord.take_ended().is_empty());

        // The job ends, and in the same tick the next one fails to start.
        rig.coord
            .request(
                "loudness",
                Some(start_refused("nothing scanned")),
                None,
                false,
                false,
            )
            .unwrap();
        rig.set_tasks(vec![doctor("done", "doctor:1", 0, 0)]);
        rig.coord.tick();
        assert_eq!(
            rig.coord.take_ended(),
            vec!["done".to_string(), "failed".to_string()]
        );
        assert!(rig.coord.take_ended().is_empty());
    }

    #[test]
    fn take_ended_counts_skipped_but_not_interrupted() {
        let _guard = jobs::RegistryGuard::hold();
        jobs::register(with_after("doctor_convert", &["doctor_formats"]));

        let rig = Rig::new(None, 0.9);
        rig.coord
            .request(
                "doctor_formats",
                Some(start_refused("no")),
                None,
                false,
                false,
            )
            .unwrap();
        rig.coord
            .request(
                "doctor_convert",
                Some(start_null()),
                Some(json!({})),
                false,
                false,
            )
            .unwrap();
        rig.set_used(0.1);
        rig.add_now(100.0);
        rig.coord.tick();
        assert_eq!(
            rig.coord.take_ended(),
            vec!["failed".to_string(), "skipped".to_string()]
        );

        let path = temp_path("take-ended");
        let rig = Rig::new(Some(path.clone()), 0.9);
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        let rig = Rig::new(Some(path), 0.1);
        rig.coord.tick();
        assert!(!interrupted_of(&rig.coord).is_empty());
        assert!(rig.coord.take_ended().is_empty());
        assert!(rig.coord.idle());
    }

    #[test]
    fn paused_job_is_the_one_holding_the_turn() {
        let rig = Rig::new(None, 0.1);
        let paused = Task {
            key: "upgrade:1:run".into(),
            kind: "upgrade".into(),
            title: "Library upgrade".into(),
            state: "running".into(),
            step_key: "paused".into(),
            ..Default::default()
        };
        assert!(rig.coord.paused_job().is_none());
        rig.set_tasks(vec![paused.clone()]);
        rig.coord.tick();
        assert_eq!(rig.coord.paused_job(), Some("Library upgrade".to_string()));
        // Another job at work: the turn is not held for nothing.
        rig.set_tasks(vec![paused.clone(), doctor("running", "doctor:1", 0, 0)]);
        rig.coord.tick();
        assert!(rig.coord.paused_job().is_none());
        let mut unpaused = paused;
        unpaused.step_key = String::new();
        rig.set_tasks(vec![unpaused]);
        rig.coord.tick();
        assert!(rig.coord.paused_job().is_none());
    }

    #[test]
    fn paused_says_whether_the_line_is_paused() {
        let rig = Rig::new(None, 0.1);
        assert!(!rig.coord.paused());
        rig.coord.set_paused(true);
        assert!(rig.coord.paused());
    }

    // ── the start gate (`gate.py`) ─────────────────────────────────────
    //
    // The `gate` tests set the process-wide `coordinator` (Python's
    // `monkeypatch.setattr(coordinator_module, 'coordinator', ...)`). They
    // hold `gate::test_lock` so they do not race each other, and a
    // `GlobalCoordinator` clears the slot when it is dropped.

    /// A guard for the process-wide coordinator: set here, cleared on drop.
    struct GlobalCoordinator;

    impl GlobalCoordinator {
        fn none() -> Self {
            set_coordinator(None);
            Self
        }

        fn hold(coord: Arc<Coordinator>) -> Self {
            set_coordinator(Some(coord));
            Self
        }
    }

    impl Drop for GlobalCoordinator {
        fn drop(&mut self) {
            set_coordinator(None);
        }
    }

    #[test]
    fn gate_queue_scheduled_without_coordinator_is_a_no_op() {
        let _jobs = jobs::RegistryGuard::hold();
        let _lock = gate::test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _global = GlobalCoordinator::none();
        // Python asserts the call returns None; `queue_scheduled` returns
        // nothing, so the check is that it does nothing without a coordinator.
        gate::queue_scheduled("loudness", None);
    }

    #[test]
    fn gate_queue_scheduled_adds_to_the_end() {
        let _jobs = jobs::RegistryGuard::hold();
        let _lock = gate::test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        jobs::register(spec_of("sched").with_build(Arc::new(|_options: &Value| {
            Ok(Box::new(|| Ok(Value::Null)))
        })));
        let rig = Rig::new(None, 0.9);
        let _global = GlobalCoordinator::hold(rig.coord.clone());
        rig.coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        gate::queue_scheduled("sched", Some(json!({"a": 1})));
        gate::queue_scheduled("sched", Some(json!({"a": 1})));
        gate::queue_scheduled("not_a_kind", None); // logged, not raised
        assert_eq!(rig.waiting_kinds(), vec!["loudness", "sched"]);
        assert_eq!(rig.coord.view()["waiting"][1]["options"], json!({"a": 1}));
    }

    #[test]
    fn waiting_response_carries_the_job_ahead() {
        let rig = Rig::new(None, 0.5);
        rig.coord
            .request("doctor_health", Some(start_null()), None, false, false)
            .unwrap();
        let out = rig
            .coord
            .request("loudness", Some(start_null()), None, false, false)
            .unwrap();
        let body = gate::waiting_response(&out);
        assert_eq!(body["ahead_title"], json!("Doctor health check"));
        assert_eq!(body["position"], json!(1));
    }

    // The two `gate` starts below need the test lock held while a start runs;
    // driving them on a runtime with `block_on` keeps the guard off the `.await`
    // path (clippy's `await_holding_lock`) while behaving the same.
    fn run_on_runtime<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn scheduled_start_without_coordinator_keeps_off_the_loop() {
        let _jobs = jobs::RegistryGuard::hold();
        let _lock = gate::test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _global = GlobalCoordinator::none();
        let threads = Arc::new(Mutex::new(Vec::<std::thread::ThreadId>::new()));
        let recorder = threads.clone();
        jobs::register(spec_of("blocking").with_on_loop(false).with_build(Arc::new(
            move |_options: &Value| {
                let recorder = recorder.clone();
                Ok(Box::new(move || {
                    recorder.lock().unwrap().push(std::thread::current().id());
                    Ok(Value::Null)
                }))
            },
        )));
        let loop_thread = std::thread::current().id();
        let out = run_on_runtime(async {
            gate::queue_scheduled_or_start("blocking", Some(json!({}))).await
        })
        .unwrap();
        assert_eq!(out, Value::Null);
        assert_eq!(threads.lock().unwrap().len(), 1);
        assert_ne!(threads.lock().unwrap()[0], loop_thread);
    }

    #[test]
    fn scheduled_start_without_coordinator_on_the_loop_kind() {
        let _jobs = jobs::RegistryGuard::hold();
        let _lock = gate::test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _global = GlobalCoordinator::none();
        jobs::register(spec_of("onloop").with_build(Arc::new(|_options: &Value| {
            Ok(Box::new(|| Ok(json!("started"))))
        })));
        let out = run_on_runtime(async {
            gate::queue_scheduled_or_start("onloop", Some(json!({}))).await
        })
        .unwrap();
        assert_eq!(out, json!("started"));
    }
}
