//! Shared types, configuration paths, errors and event vocabulary for the Rust harness.

pub mod bus;
pub mod config;
pub mod error;
pub mod paths;
pub mod types;

pub use bus::{BusEvent, EventBus};
pub use config::{AppConfig, PermissionMode, ProviderConfig, ToolPolicy};
pub use error::{DshError, Result};
pub use paths::DshPaths;
pub use types::*;
