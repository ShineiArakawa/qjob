//! The daemon: API server, scheduler and job management.

pub mod auth;
pub mod config;
pub mod engine;
pub mod error;
pub mod extract;
pub mod hold;
pub mod inspect;
pub mod jobenv;
pub mod logind;
pub mod logs;
pub mod peer;
mod reservations;
pub mod routes;
pub mod serve;
pub mod state;
pub mod topology;

pub use config::DaemonConfig;
pub use hold::hold;
pub use serve::{DaemonError, EXIT_CONFIG, run};
