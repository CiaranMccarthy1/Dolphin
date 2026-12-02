//! Application state and the UI/backend message boundary.

pub(crate) const STATUS: &str = "Disconnected";

/// Commands sent from the application to a backend worker.
pub enum Command {}

/// Events sent from a backend worker to the application.
pub enum Event {}
