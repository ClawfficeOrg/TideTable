//! TideTable TUI: data layer first, chrome later.
//!
//! The crate never writes a todo file. Each source delegates mutations to the
//! Rust core, the CLI fallback, or the hub.

pub mod app;
pub mod hub;
pub mod motion;
pub mod refresh;
pub mod review;
pub mod slug;
pub mod source;
pub mod theme;
pub mod ui;
pub mod worker;

/// Run `f` before whatever a panic does already.
///
/// Ratatui's own hook leaves raw mode and the alternate screen but not mouse capture, which
/// would keep the shell printing escape codes on every mouse move.
pub fn before_panic(f: impl Fn() + Send + Sync + 'static) {
    let next = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        f();
        next(info);
    }));
}

#[cfg(feature = "core")]
pub use source::CoreRunner;
pub use source::{
    build_snapshot, parse_utc, phase_of, resolve_todo, Action, Blocked, Detail, LocalBackend,
    LocalSource, LookItem, PhaseProgress, Running, Snapshot, Source, SourceError, TaskRef,
    TODO_SEARCH_DIRS,
};
#[cfg(any(test, not(feature = "core")))]
pub use source::{CliRunner, Runner};

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn before_panic_runs_first_and_keeps_the_hook_that_was_there() {
        // The hook is global: only panics from this thread's own child may count.
        const ME: &str = "before-panic-test";
        let mine = || std::thread::current().name() == Some(ME);
        let seen = Arc::new(Mutex::new(vec![]));
        let old = std::panic::take_hook();
        let log = seen.clone();
        std::panic::set_hook(Box::new(move |info| {
            if mine() {
                log.lock().unwrap().push("restore terminal");
            } else {
                old(info);
            }
        }));
        let log = seen.clone();
        super::before_panic(move || {
            if mine() {
                log.lock().unwrap().push("release mouse");
            }
        });
        let child = std::thread::Builder::new().name(ME.into());
        assert!(child.spawn(|| panic!("boom")).unwrap().join().is_err());
        assert_eq!(*seen.lock().unwrap(), ["release mouse", "restore terminal"]);
    }
}
