//! TideTable's core: the todo model, storage and the file lock. Nothing here prints.
//!
//! The Python CLI works on the same files at the same time, so the lock, the guard and
//! the write protocol follow `tidetable/jsonio.py` step for step. `docs/rust-port.md`
//! is the contract.
//!
//! ```no_run
//! use tidetable_core::{FileLock, Todo};
//!
//! # fn main() -> tidetable_core::Result<()> {
//! let _lock = FileLock::acquire("docs/todo.json")?;
//! let mut todo = Todo::load("docs/todo.json")?; // inside the lock, or an update is lost
//! todo.data_mut().insert("meta".into(), serde_json::json!({}));
//! todo.save("docs/todo.json")?;
//! # Ok(())
//! # }
//! ```

pub mod agents;
pub mod commands;
pub mod convert;
mod error;
pub mod events;
#[cfg(feature = "hub")]
pub mod hub;
pub mod json;
pub mod lock;
pub mod model;
pub mod mutations;
pub mod paths;
pub mod runs;
pub mod schedule;
pub mod sidebar;
mod sys;
mod time;
pub mod validation;

/// Text and exit status for a future CLI to print and return.
#[derive(Debug, PartialEq)]
pub struct TextOutput {
    pub text: String,
    pub exit_code: u8,
}

impl TextOutput {
    fn success(text: String) -> Self {
        Self { text, exit_code: 0 }
    }
    fn failure(text: String) -> Self {
        Self { text, exit_code: 1 }
    }
}

pub use error::{Error, Result};
pub use lock::{FileLock, LockOptions};
pub use model::{Phase, Status, Task, Todo};
pub use time::utc_now;

/// The todo format's definition: the same file the Python package ships, not a copy.
pub const SCHEMA: &str = include_str!("../../../tidetable/schema/todo-v1.schema.json");
