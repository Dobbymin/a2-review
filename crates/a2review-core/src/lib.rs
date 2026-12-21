pub mod adapters;
pub mod agy_isolation;
pub mod config;
pub mod daemon;
pub mod detect;
mod diff_paths;
pub mod doctor;
pub mod engine;
pub mod events;
pub mod gate;
pub mod github;
pub mod model;
pub mod store;
pub mod worktree;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum A2ReviewError {
    #[error("config error: {0}")]
    Config(String),
    #[error("github cli error: {0}")]
    GitHub(String),
    #[error("git error: {0}")]
    Git(String),
    #[error("daemon error: {0}")]
    Daemon(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, A2ReviewError>;
