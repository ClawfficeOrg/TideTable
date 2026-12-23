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

mod error;
pub mod events;
pub mod json;
pub mod lock;
pub mod model;
mod sys;
mod time;

pub use error::{Error, Result};
pub use lock::{FileLock, LockOptions};
pub use model::{Phase, Status, Task, Todo};
pub use time::utc_now;

/// The todo format's definition: the same file the Python package ships, not a copy.
pub const SCHEMA: &str = include_str!("../../../tidetable/schema/todo-v1.schema.json");
