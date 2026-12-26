//! The kinds of heavy library job the maintenance line knows about.
//!
//! Each kind is described once by a [`JobSpec`]. The route modules register
//! how to start their kind (`build`); the coordinator only looks kinds up
//! here. This module must not import the coordinator (the coordinator
//! imports it).
//!
//! Ports `downtify/maintenance/jobs.py`.

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value};

/// The message a `build` raises when there is none (`_cannot_rebuild`).
const CANNOT_REBUILD_MESSAGE: &str = "This job cannot be started from saved options yet";

/// Raised by a `build` that cannot make a start from the saved options (for
/// example an uploaded file that is gone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CannotRebuild(pub String);

impl CannotRebuild {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The message Python's `CannotRebuild` carries.
    pub fn message(&self) -> &str {
        &self.0
    }
}

/// A job's saved options: the JSON object a route kept.
pub type Options = Value;

/// Why a start did not begin a run (`NotReady` and a route's refusal in
/// the Python original).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The job cannot begin yet (for example the Doctor is busy with
    /// another job). The run stays first in line and is tried again on a
    /// later tick; it is not recorded as failed.
    NotReady,
    /// A route's start refusing: a sentence, and the refusal's own code
    /// when it has one (Python's `HTTPException.detail`).
    Refused { text: String, code: Option<String> },
}

/// A start: what a `build` makes. Calling it begins the job and returns its
/// own answer (the route's JSON), or why it did not begin. It may be called
/// again after a [`StartError::NotReady`] (kept for the next turn).
pub type Start = Box<dyn FnMut() -> Result<Value, StartError> + Send>;

/// Makes the start function for a run from its saved options
/// (`JobSpec.build`).
pub type Build = Arc<dyn Fn(&Options) -> Result<Start, CannotRebuild> + Send + Sync>;

/// Merges a new request's options into a waiting run's (`JobSpec.merge`).
pub type Merge = Arc<dyn Fn(&Options, &Options) -> Options + Send + Sync>;

/// Calls a run's options when it ends without its job having started
/// (`JobSpec.on_drop`).
pub type OnDrop = Arc<dyn Fn(&Options) + Send + Sync>;

/// The "stopped by a restart" row a run of a kind stands for
/// (`JobSpec.slot`).
pub type Slot = Arc<dyn Fn(&Options) -> Value + Send + Sync>;

/// One kind of heavy library job (`JobSpec`).
#[derive(Clone)]
pub struct JobSpec {
    pub kind: String,
    pub title: String,
    /// The Vue route name that shows this job.
    pub screen: String,
    /// `Task.kind` and the start of `Task.title` of its task record.
    pub task_kind: String,
    pub task_title_prefix: String,
    /// Makes the start function for a run from its saved options.
    pub build: Build,
    /// Whether the start function must run on the server's event loop (it
    /// creates asyncio tasks). Otherwise it may block and runs in a worker
    /// thread.
    pub on_loop: bool,
    /// Kinds this one depends on.
    pub after: Vec<String>,
    /// A short fix a person made to one song (Replace audio, one merge): it
    /// goes to the front of the queue instead of running alongside another
    /// job.
    pub hand_fix: bool,
    /// Only one waiting run of this kind at a time.
    pub unique: bool,
    /// Called with a run's options when the run ends without its job having
    /// started: removed from the line, failed or skipped before it began,
    /// or unable to be built. Never called with the coordinator's lock held;
    /// may be called more than once for one run, so it must not mind.
    pub on_drop: Option<OnDrop>,
    /// For a `unique` kind: a request made while a run of it already waits
    /// joins that run, and `merge(waiting, new)` gives the run's options from
    /// then on. `None`: the new request's options are dropped.
    pub merge: Option<Merge>,
    /// Which "stopped by a restart" row a run of this kind stands for.
    /// `None`: one row per kind for a `unique` kind, one per set of options
    /// for any other.
    pub slot: Option<Slot>,
    /// The end of `Task.key` of its task records, when the title prefix is
    /// shared with another kind (the Library upgrade's `:scan` and `:run`).
    /// Empty: any key.
    pub task_key_suffix: String,
    /// The Maintenance page's section that shows this job (its id, the
    /// page's `#hash`). Empty: the job has none; `screen` shows it.
    pub section: String,
}

impl JobSpec {
    /// A spec with the documented defaults: on the loop, one waiting run at
    /// a time, no build (so it cannot be rebuilt yet).
    pub fn new(
        kind: impl Into<String>,
        title: impl Into<String>,
        screen: impl Into<String>,
        task_kind: impl Into<String>,
        task_title_prefix: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            title: title.into(),
            screen: screen.into(),
            task_kind: task_kind.into(),
            task_title_prefix: task_title_prefix.into(),
            build: cannot_rebuild(),
            on_loop: true,
            after: Vec::new(),
            hand_fix: false,
            unique: true,
            on_drop: None,
            merge: None,
            slot: None,
            task_key_suffix: String::new(),
            section: String::new(),
        }
    }

    pub fn with_build(mut self, build: Build) -> Self {
        self.build = build;
        self
    }

    pub fn with_on_loop(mut self, on_loop: bool) -> Self {
        self.on_loop = on_loop;
        self
    }

    pub fn with_after(mut self, after: Vec<String>) -> Self {
        self.after = after;
        self
    }

    pub fn with_hand_fix(mut self, hand_fix: bool) -> Self {
        self.hand_fix = hand_fix;
        self
    }

    pub fn with_unique(mut self, unique: bool) -> Self {
        self.unique = unique;
        self
    }

    pub fn with_on_drop(mut self, on_drop: OnDrop) -> Self {
        self.on_drop = Some(on_drop);
        self
    }

    pub fn with_merge(mut self, merge: Merge) -> Self {
        self.merge = Some(merge);
        self
    }

    pub fn with_slot(mut self, slot: Slot) -> Self {
        self.slot = Some(slot);
        self
    }

    pub fn with_task_key_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.task_key_suffix = suffix.into();
        self
    }

    pub fn with_section(mut self, section: impl Into<String>) -> Self {
        self.section = section.into();
        self
    }
}

/// The default `build`: it cannot make a start from saved options yet
/// (`_cannot_rebuild`).
fn cannot_rebuild() -> Build {
    Arc::new(|_options| Err(CannotRebuild::new(CANNOT_REBUILD_MESSAGE)))
}

/// The slot (see [`JobSpec::slot`]) of a run of `kind` (`slot_of`).
pub fn slot_of(kind: &str, options: Option<&Value>) -> Value {
    let Some(spec) = get(kind) else {
        return Value::Null;
    };
    let options = match options {
        Some(Value::Object(_)) => options.cloned().unwrap_or(Value::Null),
        _ => Value::Object(Map::new()),
    };
    if spec.slot.is_none() && spec.unique {
        return Value::Null;
    }
    if let Some(slot) = &spec.slot {
        return slot(&options);
    }
    // `json.dumps(options, sort_keys=True, default=str)`: `serde_json::Map`
    // is already sorted without `preserve_order` (DEV-27), and every value is
    // already JSON, so `default=str` has nothing to do.
    Value::String(serde_json::to_string(&options).unwrap_or_default())
}

/// The kinds, in registration order (Python's dict keeps first-insertion
/// position when a kind is registered again).
fn registry() -> &'static Mutex<Vec<(String, JobSpec)>> {
    static REGISTRY: OnceLock<Mutex<Vec<(String, JobSpec)>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(builtin_specs()))
}

/// Add a kind. Registering the same kind again replaces it in place
/// (`register`).
pub fn register(spec: JobSpec) {
    let mut specs = registry().lock().expect("maintenance jobs lock");
    if let Some(entry) = specs.iter_mut().find(|(kind, _)| *kind == spec.kind) {
        entry.1 = spec;
    } else {
        specs.push((spec.kind.clone(), spec));
    }
}

/// The spec of a kind, if it is registered (`get`).
pub fn get(kind: &str) -> Option<JobSpec> {
    registry()
        .lock()
        .expect("maintenance jobs lock")
        .iter()
        .find(|(name, _)| name == kind)
        .map(|(_name, spec)| spec.clone())
}

/// Every registered kind (`all_specs`), in registration order.
pub fn all_specs() -> Vec<(String, JobSpec)> {
    registry().lock().expect("maintenance jobs lock").clone()
}

/// Drop a kind. The Python tests reach into `jobs._specs`; this is the same
/// thing with a name.
pub fn remove(kind: &str) -> Option<JobSpec> {
    let mut specs = registry().lock().expect("maintenance jobs lock");
    let index = specs.iter().position(|(name, _)| name == kind)?;
    Some(specs.remove(index).1)
}

/// The lock tests hold while they change the registry, so a test's
/// register/inspect/restore sequence is not interleaved with another
/// test's. The registry is process-wide, and Rust runs tests in threads.
#[cfg(test)]
pub(crate) fn test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Holds the registry lock for a test and puts every registered kind back
/// as it was when it is dropped (the Python `registry` fixture: `saved =
/// jobs.all_specs()`, restore the same kinds afterwards).
#[cfg(test)]
pub(crate) struct RegistryGuard {
    saved: Vec<(String, JobSpec)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl RegistryGuard {
    pub(crate) fn hold() -> Self {
        let lock = test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = all_specs();
        Self { saved, _lock: lock }
    }
}

#[cfg(test)]
impl Drop for RegistryGuard {
    fn drop(&mut self) {
        // Put the saved kinds back first (this replaces the ones still
        // there), then let go of any kind a test added: a built-in kind is
        // never missing for a test running on another thread at the same
        // time.
        let saved: std::collections::HashSet<String> =
            self.saved.iter().map(|(kind, _)| kind.clone()).collect();
        for (_, spec) in &self.saved {
            register(spec.clone());
        }
        let added: Vec<String> = all_specs()
            .into_iter()
            .map(|(kind, _)| kind)
            .filter(|kind| !saved.contains(kind))
            .collect();
        for kind in added {
            remove(&kind);
        }
    }
}

/// A live read-only view of the registry (`specs_view`): a fresh snapshot,
/// so kinds registered later show up. The coordinator's `HEAVY_KINDS`.
pub fn specs_view() -> Vec<(String, JobSpec)> {
    all_specs()
}

/// The built-in kinds, registered when the module is first used (`for _spec
/// in (...)` at the end of `jobs.py`). The titles come from the notifications
/// routes; the Upgrade's scan and run share task kind `upgrade`, told apart
/// by the task key suffix.
fn builtin_specs() -> Vec<(String, JobSpec)> {
    let specs = vec![
        JobSpec::new(
            "upgrade_scan",
            "Library upgrade scan",
            "Maintenance",
            "upgrade",
            "Library upgrade",
        )
        .with_task_key_suffix(":scan")
        .with_section("library-upgrade"),
        JobSpec::new(
            "upgrade_run",
            "Library upgrade",
            "Maintenance",
            "upgrade",
            "Library upgrade",
        )
        .with_task_key_suffix(":run")
        .with_section("library-upgrade"),
        JobSpec::new(
            "doctor_health",
            "Doctor health check",
            "Maintenance",
            "doctor",
            "Doctor health check",
        )
        .with_section("doctor"),
        JobSpec::new(
            "doctor_formats",
            "Find formats to convert",
            "Maintenance",
            "doctor",
            "Doctor: find formats",
        )
        .with_section("doctor"),
        JobSpec::new(
            "doctor_convert",
            "Convert to MP3",
            "Maintenance",
            "doctor",
            "Doctor: convert to MP3",
        )
        .with_section("doctor"),
        JobSpec::new(
            "doctor_broken",
            "Find broken songs",
            "Maintenance",
            "doctor",
            "Doctor: find broken songs",
        )
        .with_section("doctor"),
        JobSpec::new(
            "loudness",
            "Loudness scan",
            "Maintenance",
            "loudness",
            "Loudness",
        )
        .with_section("loudness"),
        JobSpec::new(
            "low_bitrate_find",
            "Find low-bitrate songs",
            "Maintenance",
            "low_bitrate",
            "Low bitrate",
        )
        .with_section("low-bitrate"),
    ];
    specs
        .into_iter()
        .map(|spec| (spec.kind.clone(), spec))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one_start() -> Build {
        Arc::new(|_options| Ok(Box::new(|| Ok(json!(1)))))
    }

    #[test]
    fn register_and_get() {
        let _guard = RegistryGuard::hold();
        let spec = JobSpec::new("x_job", "X", "Maintenance", "x", "X").with_build(one_start());
        register(spec);
        assert_eq!(get("x_job").map(|spec| spec.title), Some("X".to_string()));
        assert!(all_specs().iter().any(|(kind, _)| kind == "x_job"));
        // The coordinator's view sees kinds registered later.
        assert!(specs_view().iter().any(|(kind, _)| kind == "x_job"));
        remove("x_job");
    }

    #[test]
    fn register_again_replaces() {
        let _guard = RegistryGuard::hold();
        let first = JobSpec::new("y_job", "Y", "Maintenance", "y", "Y");
        let second = JobSpec::new("y_job", "Y2", "Maintenance", "y", "Y");
        register(first);
        register(second);
        assert_eq!(get("y_job").map(|spec| spec.title), Some("Y2".to_string()));
        remove("y_job");
    }

    #[test]
    fn existing_kinds_kept() {
        let _guard = RegistryGuard::hold();
        for kind in [
            "upgrade_scan",
            "upgrade_run",
            "doctor_health",
            "doctor_formats",
            "doctor_convert",
            "doctor_broken",
            "loudness",
            "low_bitrate_find",
        ] {
            assert!(get(kind).is_some(), "missing kind {kind}");
        }
    }

    #[test]
    fn unknown_kind_is_none() {
        let _guard = RegistryGuard::hold();
        assert!(get("nope").is_none());
    }

    #[test]
    fn defaults_and_unbuilt_kinds_cannot_rebuild() {
        let _guard = RegistryGuard::hold();
        // The route modules give the built-in kinds their builds, so the
        // defaults are checked on a kind nothing has built.
        let spec = JobSpec::new("z_job", "Z", "Maintenance", "z", "Z");
        assert_eq!(
            (spec.on_loop, spec.after.clone(), spec.hand_fix, spec.unique),
            (true, Vec::<String>::new(), false, true)
        );
        assert_eq!(
            (*spec.build)(&json!({})).err(),
            Some(CannotRebuild::new(CANNOT_REBUILD_MESSAGE))
        );
    }

    #[test]
    fn unique_kind_without_slot_has_no_slot() {
        let _guard = RegistryGuard::hold();
        // A `unique` kind with no `slot` yields no slot; any other kind is
        // identified by its options.
        let spec = JobSpec::new("w_job", "W", "Maintenance", "w", "W").with_unique(false);
        register(spec);
        assert_eq!(
            slot_of("w_job", Some(&json!({"b": 1, "a": 2}))),
            json!("{\"a\":2,\"b\":1}")
        );
        remove("w_job");
        assert_eq!(slot_of("upgrade_scan", None), Value::Null);
    }
}
