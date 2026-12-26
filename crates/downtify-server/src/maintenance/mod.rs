//! The maintenance line: the kinds of heavy library job the server runs one
//! at a time, and the coordinator that queues them. Ports
//! `downtify/maintenance/`.
//!
//! [`jobs`] (the registry of job kinds) is here first; the coordinator, the
//! start gate, the focus switch and the memory guard follow it.

pub mod coordinator;
pub mod focus;
pub mod gate;
pub mod jobs;
pub mod memory_guard;
