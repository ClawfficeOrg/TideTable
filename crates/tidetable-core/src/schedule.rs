//! What can be worked on right now. The rules are `tidetable/cli.py`'s; see "Scheduling
//! semantics are the contract" in AGENTS.md before changing either.

use std::collections::HashSet;

use serde_json::Value;

use crate::events::env_get;
use crate::paths::{norm_path, normed_conflict};
use crate::{sys, time, Phase, Status, Task, Todo};

/// Sort key that orders 1.0.10 after 1.0.9, and ids that are not numbers after those that are.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IdKey {
    Numbers(Vec<u128>),
    Text(String),
}

pub fn id_key(id: &str) -> IdKey {
    match id.split('.').map(str::parse).collect() {
        Ok(numbers) => IdKey::Numbers(numbers),
        Err(_) => IdKey::Text(id.to_string()),
    }
}

/// Who this process is, for claims: `$TIDETABLE_OWNER`, or host:pid.
pub fn default_owner() -> String {
    match env_get("OWNER").as_deref().map(str::trim) {
        Some(named) if !named.is_empty() => named.to_string(),
        _ => format!("{}:{}", sys::hostname(), std::process::id()),
    }
}

impl Status {
    /// Done as far as the graph goes. The look status still owes a person's check.
    pub fn satisfies_prerequisite(self) -> bool {
        matches!(self, Status::Done | Status::NeedsHumanLook)
    }

    /// No longer going to be worked on.
    pub fn is_terminal(self) -> bool {
        !matches!(self, Status::Pending | Status::InProgress)
    }
}

impl Task<'_> {
    fn is(self, status: Status) -> bool {
        self.status() == Some(status)
    }

    /// True when a claim has run out, including a claim with no expiry recorded: a task
    /// claimed before 0.5 has no lease fields at all.
    pub fn lease_expired(self) -> bool {
        self.lease_expires_at()
            .and_then(time::parse_ts)
            .is_none_or(|expires| time::now() >= expires)
    }

    /// True when `owner` may take this in-progress task: it is theirs, unclaimed or stale.
    pub fn claimable_by(self, owner: &str) -> bool {
        match self.claimed_by() {
            None | Some("") => true,
            Some(holder) => holder == owner || self.lease_expired(),
        }
    }
}

impl Phase<'_> {
    /// True when no task in the phase will be worked on again.
    pub fn is_complete(self) -> bool {
        self.tasks()
            .all(|t| t.status().is_some_and(Status::is_terminal))
    }
}

/// What is finished, looked up once per question.
struct Finished<'a> {
    tasks: HashSet<&'a str>,
    phases: HashSet<&'a str>,
}

impl<'a> Finished<'a> {
    fn of(todo: &'a Todo) -> Self {
        Finished {
            tasks: todo
                .tasks()
                .filter(|(_, t)| t.status().is_some_and(Status::satisfies_prerequisite))
                .filter_map(|(_, t)| t.id())
                .collect(),
            phases: complete_phase_ids(todo),
        }
    }

    fn blockers(&self, phase: Phase, task: Task) -> Vec<String> {
        let tasks = task.prerequisites().into_iter();
        let phases = phase.prerequisites().into_iter();
        tasks
            .filter(|id| !self.tasks.contains(id))
            .map(|id| format!("task {id}"))
            .chain(
                phases
                    .filter(|id| !self.phases.contains(id))
                    .map(|id| format!("phase {id}")),
            )
            .collect()
    }
}

pub fn complete_phase_ids(todo: &Todo) -> HashSet<&str> {
    todo.phases()
        .filter(|p| p.is_complete())
        .filter_map(Phase::id)
        .collect()
}

pub fn find_task<'a>(todo: &'a Todo, id: &str) -> Option<(Phase<'a>, Task<'a>)> {
    todo.tasks().find(|(_, t)| t.id() == Some(id))
}

/// Reasons this task cannot start yet. Empty means runnable.
pub fn blockers_for(todo: &Todo, phase: Phase, task: Task) -> Vec<String> {
    Finished::of(todo).blockers(phase, task)
}

fn sort_by_id(tasks: &mut [Task]) {
    tasks.sort_by_cached_key(|t| id_key(t.id().unwrap_or_default()));
}

/// Every pending task whose task and phase prerequisites are all satisfied, in scheduling order.
pub fn ready_tasks(todo: &Todo) -> Vec<Task<'_>> {
    let finished = Finished::of(todo);
    let mut ready: Vec<_> = todo
        .tasks()
        .filter(|(p, t)| t.is(Status::Pending) && finished.blockers(*p, *t).is_empty())
        .collect();
    ready.sort_by_cached_key(|(phase, task)| {
        let key = if phase.data().get("task_order").and_then(Value::as_str) == Some("array") {
            phase.id()
        } else {
            task.id()
        };
        id_key(key.unwrap_or_default())
    });
    ready.into_iter().map(|(_, task)| task).collect()
}

pub fn in_progress_tasks(todo: &Todo) -> Vec<Task<'_>> {
    let mut tasks: Vec<_> = todo
        .tasks()
        .map(|(_, t)| t)
        .filter(|t| t.is(Status::InProgress))
        .collect();
    sort_by_id(&mut tasks);
    tasks
}

/// Pending tasks that are not runnable, with the reasons each is stuck, in id order.
pub fn blocked_tasks(todo: &Todo) -> Vec<(Task<'_>, Vec<String>)> {
    let finished = Finished::of(todo);
    let mut out: Vec<_> = todo
        .tasks()
        .filter(|(_, t)| t.is(Status::Pending))
        .map(|(p, t)| (t, finished.blockers(p, t)))
        .filter(|(_, reasons)| !reasons.is_empty())
        .collect();
    out.sort_by_cached_key(|(t, _)| id_key(t.id().unwrap_or_default()));
    out
}

/// The single task `owner` should pick up.
///
/// With `resume`, an in-progress task wins when it is the caller's own or its lease has run
/// out: its session may have crashed, and nothing downstream unblocks until it is finished.
/// One that another agent actively holds is never handed out. With `disjoint`, a pending task
/// whose owned paths collide with work in progress is skipped too.
pub fn find_next<'a>(
    todo: &'a Todo,
    owner: &str,
    resume: bool,
    disjoint: bool,
) -> Option<Task<'a>> {
    let running = in_progress_tasks(todo);
    if resume {
        if let Some(task) = running.iter().find(|t| t.claimable_by(owner)) {
            return Some(*task);
        }
    }
    let mut ready = ready_tasks(todo);
    if disjoint {
        ready = disjoint_tasks(&ready, &running).0;
    }
    ready.first().copied()
}

/// A task with its `touches`, as written and normalised.
struct Owned<'a> {
    task: Task<'a>,
    paths: Vec<(&'a str, String)>,
}

impl<'a> Owned<'a> {
    fn of(task: &Task<'a>) -> Self {
        let paths = task.touches().into_iter().map(|p| (p, norm_path(p)));
        Owned {
            task: *task,
            paths: paths.collect(),
        }
    }

    fn overlaps(&self, other: &Owned) -> Vec<String> {
        let mut hits = Vec::new();
        for (a, a_norm) in &self.paths {
            for (b, b_norm) in &other.paths {
                if a_norm == b_norm && !a_norm.is_empty() {
                    hits.push(a.to_string());
                } else if normed_conflict(a_norm, b_norm) {
                    hits.push(format!("{a} ~ {b}"));
                }
            }
        }
        hits.sort();
        hits.dedup();
        hits
    }
}

/// Every path pair between two tasks that collides, rendered for a human.
pub fn overlapping_paths(first: Task, second: Task) -> Vec<String> {
    Owned::of(&first).overlaps(&Owned::of(&second))
}

/// Two tasks that must not run together, and why.
#[derive(Debug)]
pub struct Conflict<'a> {
    pub a: Task<'a>,
    pub b: Task<'a>,
    pub paths: Vec<String>,
}

/// Every pair among `tasks` that owns overlapping paths.
pub fn touch_conflicts<'a>(tasks: &[Task<'a>]) -> Vec<Conflict<'a>> {
    let owned: Vec<_> = tasks.iter().map(Owned::of).collect();
    let mut out = Vec::new();
    for (i, first) in owned.iter().enumerate() {
        for second in &owned[i + 1..] {
            let paths = first.overlaps(second);
            if !paths.is_empty() {
                out.push(Conflict {
                    a: first.task,
                    b: second.task,
                    paths,
                });
            }
        }
    }
    out
}

/// A task held back by `disjoint_tasks`, and the tasks it collides with.
#[derive(Debug)]
pub struct Deferred<'a> {
    pub task: Task<'a>,
    pub conflicts_with: Vec<Task<'a>>,
}

/// Split `tasks` into a conflict-free set and the rest.
///
/// Greedy in the order given, so the answer is stable across runs and the first task wins a
/// contested path. `claimed` tasks hold their paths too: an agent is editing those files now.
pub fn disjoint_tasks<'a>(
    tasks: &[Task<'a>],
    claimed: &[Task<'a>],
) -> (Vec<Task<'a>>, Vec<Deferred<'a>>) {
    let mut taken: Vec<_> = claimed.iter().map(Owned::of).collect();
    let (mut selected, mut deferred) = (Vec::new(), Vec::new());
    for task in tasks {
        let owned = Owned::of(task);
        let conflicts_with: Vec<_> = taken
            .iter()
            .filter(|held| !owned.overlaps(held).is_empty())
            .map(|held| held.task)
            .collect();
        if conflicts_with.is_empty() {
            selected.push(*task);
            taken.push(owned);
        } else {
            deferred.push(Deferred {
                task: *task,
                conflicts_with,
            });
        }
    }
    (selected, deferred)
}

/// Tasks by `parallel_group`, in file order. The group is a label and schedules nothing.
pub fn parallel_groups(todo: &Todo) -> Vec<(&str, Vec<Task<'_>>)> {
    let mut groups: Vec<(&str, Vec<Task>)> = Vec::new();
    for (_, task) in todo.tasks() {
        let group = task.data().get("parallel_group").and_then(Value::as_str);
        let Some(name) = group.filter(|name| !name.is_empty()) else {
            continue;
        };
        match groups.iter_mut().find(|(known, _)| *known == name) {
            Some((_, tasks)) => tasks.push(task),
            None => groups.push((name, vec![task])),
        }
    }
    groups
}
