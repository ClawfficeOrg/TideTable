//! Local tick marks for the human review checklist.
//!
//! Ticks are a reading aid, not tidetable state, so they live in a sidecar under
//! `.tidetable/` and never in the todo file (AGENTS.md: the CLI is the only todo writer).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::source::LookItem;

pub const SIDECAR: &str = ".tidetable/review-ticks.json";

/// One success criterion as it read when it was ticked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Check {
    text: String,
    on: bool,
}

/// One task's checklist for one trip through the review queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    /// When the task was deferred for this look; `None` when the event log did not say.
    #[serde(default)]
    round: Option<String>,
    checks: Vec<Check>,
}

type Items = BTreeMap<String, Item>;

/// project -> task id -> checklist. Holds every queued task; only ticked ones are saved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ticks {
    path: Option<PathBuf>,
    map: BTreeMap<String, Items>,
}

fn ticked(items: &Items) -> Items {
    items
        .iter()
        .filter(|(_, i)| i.checks.iter().any(|c| c.on))
        .map(|(k, i)| (k.clone(), i.clone()))
        .collect()
}

impl Ticks {
    /// In-memory only, starting empty; tests use this.
    pub fn memory() -> Self {
        Self::default()
    }

    /// The sidecar for a run: `--read-only` shows the saved ticks but never writes the file.
    pub fn open(base: &Path, read_only: bool) -> Self {
        let mut t = Self::load(base);
        if read_only {
            t.path = None;
        }
        t
    }

    /// Load `<base>/.tidetable/review-ticks.json`; a missing or damaged file starts empty,
    /// and so does one from before 0.13, whose ticks did not say what they were for.
    pub fn load(base: &Path) -> Self {
        let path = base.join(SIDECAR);
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            map,
        }
    }

    pub fn get(&self, project: &str, task: &str, idx: usize) -> bool {
        self.map
            .get(project)
            .and_then(|t| t.get(task))
            .and_then(|i| i.checks.get(idx))
            .is_some_and(|c| c.on)
    }

    /// Match the ticks to the review queue as it is now. A tick survives only while its task
    /// stays queued, in the same round, with the same criterion text; anything else needs a
    /// fresh look. `rounds` is each task's last `look_defer` time, where the log still has it.
    pub fn sync(&mut self, project: &str, queue: &[LookItem], rounds: &HashMap<String, String>) {
        let mut old = self.map.remove(project).unwrap_or_default();
        let before = ticked(&old);
        let mut new = Items::new();
        for q in queue {
            let mut was = old.remove(&q.id).unwrap_or_default();
            // No time means the event aged out of the history we read, not a new round.
            let round = rounds.get(&q.id).cloned().or_else(|| was.round.clone());
            if round != was.round {
                was.checks.clear();
            }
            let checks = q
                .success
                .iter()
                .map(|text| {
                    let same = was.checks.iter().position(|c| &c.text == text);
                    Check {
                        text: text.clone(),
                        on: same.is_some_and(|i| was.checks.remove(i).on),
                    }
                })
                .collect();
            new.insert(q.id.clone(), Item { round, checks });
        }
        let changed = ticked(&new) != before;
        self.map.insert(project.into(), new);
        if changed {
            self.save();
        }
    }

    /// True when the task has criteria and every one is ticked.
    pub fn all(&self, project: &str, task: &str, total: usize) -> bool {
        total > 0 && (0..total).all(|i| self.get(project, task, i))
    }

    /// Flip one criterion of a task that [`Ticks::sync`] has seen in the queue.
    pub fn toggle(&mut self, project: &str, task: &str, idx: usize) {
        let check = self
            .map
            .get_mut(project)
            .and_then(|t| t.get_mut(task))
            .and_then(|i| i.checks.get_mut(idx));
        if let Some(c) = check {
            c.on = !c.on;
            self.save();
        }
    }

    /// Best effort: a failed save costs the user a tick on restart, not a crash.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        let saved: BTreeMap<_, _> = self
            .map
            .iter()
            .map(|(project, items)| (project, ticked(items)))
            .filter(|(_, items)| !items.is_empty())
            .collect();
        let Ok(text) = serde_json::to_string_pretty(&saved) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, success: &[&str]) -> LookItem {
        LookItem {
            id: id.into(),
            success: success.iter().map(|s| s.to_string()).collect(),
            ..LookItem::default()
        }
    }

    fn round(id: &str, at: &str) -> HashMap<String, String> {
        HashMap::from([(id.to_string(), at.to_string())])
    }

    /// Ticks for one queued task "1.1" with criteria a, b and c, all ticked, in round "t1".
    fn full() -> Ticks {
        let mut t = Ticks::memory();
        t.sync("p", &[item("1.1", &["a", "b", "c"])], &round("1.1", "t1"));
        (0..3).for_each(|i| t.toggle("p", "1.1", i));
        assert!(t.all("p", "1.1", 3));
        t
    }

    #[test]
    fn ticks_persist_through_the_sidecar() {
        let dir = std::env::temp_dir().join(format!("tt-ticks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let queue = [item("1.1", &["a", "b"]), item("1.2", &["z"])];
        let mut t = Ticks::load(&dir);
        t.sync("p", &queue, &round("1.1", "t1"));
        assert!(
            !dir.join(SIDECAR).exists(),
            "nothing ticked, nothing to save"
        );
        t.toggle("p", "1.1", 1);
        assert!(t.get("p", "1.1", 1) && !t.all("p", "1.1", 2));
        t.toggle("p", "1.1", 0);
        let mut again = Ticks::load(&dir);
        again.sync("p", &queue, &round("1.1", "t1"));
        assert!(again.all("p", "1.1", 2));
        // Rejected and deferred again while no TUI was open: the saved ticks do not count.
        let mut later = Ticks::load(&dir);
        later.sync("p", &queue, &round("1.1", "t2"));
        assert!(!later.get("p", "1.1", 0) && !later.get("p", "1.1", 1));
        assert!(!Ticks::load(&dir).get("p", "1.1", 0), "cleared on disk too");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_task_that_leaves_the_queue_comes_back_unticked() {
        let mut t = full();
        t.sync("p", &[], &HashMap::new());
        t.sync("p", &[item("1.1", &["a", "b", "c"])], &HashMap::new());
        assert!((0..3).all(|i| !t.get("p", "1.1", i)));
    }

    #[test]
    fn only_edited_criteria_lose_their_tick() {
        let mut t = full();
        // b reworded, a and c swapped, d new.
        t.sync(
            "p",
            &[item("1.1", &["c", "b!", "a", "d"])],
            &round("1.1", "t1"),
        );
        let on: Vec<bool> = (0..4).map(|i| t.get("p", "1.1", i)).collect();
        assert_eq!(on, [true, false, true, false]);
        // The same text twice: one tick is one tick.
        t.sync("p", &[item("1.1", &["a", "a"])], &round("1.1", "t1"));
        assert!(t.get("p", "1.1", 0) && !t.get("p", "1.1", 1));
    }

    #[test]
    fn a_defer_event_that_ages_out_of_the_history_is_not_a_new_round() {
        let queue = [item("1.1", &["a", "b", "c"])];
        let mut t = full();
        t.sync("p", &queue, &HashMap::new());
        assert!(t.all("p", "1.1", 3));
        t.sync("p", &queue, &round("1.1", "t2"));
        assert!(!t.get("p", "1.1", 0));
    }

    #[test]
    fn syncing_one_project_leaves_the_others_alone() {
        let mut t = full();
        t.sync("q", &[], &HashMap::new());
        assert!(t.all("p", "1.1", 3));
    }

    #[test]
    fn read_only_shows_saved_ticks_but_never_writes() {
        let dir = std::env::temp_dir().join(format!("tt-ticks-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let queue = [item("1.1", &["a", "b"])];
        // No sidecar yet: ticking in a read-only run must not create one.
        let mut t = Ticks::open(&dir, true);
        t.sync("p", &queue, &HashMap::new());
        t.toggle("p", "1.1", 0);
        assert!(t.get("p", "1.1", 0));
        assert!(!dir.join(SIDECAR).exists());
        // An existing sidecar is shown, and left byte-for-byte as it was, also when a sync
        // drops ticks.
        let mut rw = Ticks::open(&dir, false);
        rw.sync("p", &queue, &HashMap::new());
        rw.toggle("p", "1.1", 1);
        let before = std::fs::read(dir.join(SIDECAR)).unwrap();
        let mut t = Ticks::open(&dir, true);
        assert!(t.get("p", "1.1", 1));
        t.sync("p", &queue, &HashMap::new());
        t.toggle("p", "1.1", 0);
        t.sync("p", &[], &HashMap::new());
        assert_eq!(std::fs::read(dir.join(SIDECAR)).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn damaged_or_old_sidecar_starts_empty() {
        let dir = std::env::temp_dir().join(format!("tt-ticks-bad-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".tidetable")).unwrap();
        for text in ["{not json", r#"{"p": {"1": [true, true]}}"#] {
            std::fs::write(dir.join(SIDECAR), text).unwrap();
            assert!(!Ticks::load(&dir).get("p", "1", 0), "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
