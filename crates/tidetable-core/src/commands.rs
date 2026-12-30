//! The `--json` answer and exit code of each command that only reads.
//!
//! Shapes and codes are in `docs/rust-port.md`. `ready` and `next` exit 1 when nothing is
//! runnable: that means "no work", not "broken".

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::agents::Tiers;
use crate::events::{events_path, read_events};
use crate::lock::tidy;
use crate::schedule::{
    blocked_tasks, blockers_for, complete_phase_ids, disjoint_tasks, find_next, find_task,
    in_progress_tasks, parallel_groups, ready_tasks, touch_conflicts,
};
use crate::{Phase, Result, Status, Task, TextOutput, Todo};

/// What a command prints with `--json`, and the code it exits with.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub json: Value,
    pub exit_code: u8,
}

fn ok(json: Value) -> Output {
    Output { json, exit_code: 0 }
}

pub fn conflicts(path: &Path) -> Result<Output> {
    let path = tidy(&crate::json::with_suffix(path, ".conflicts.jsonl"));
    let conflicts = crate::events::read_lines(&path)?;
    Ok(ok(json!({"path":path, "conflicts":conflicts})))
}

pub(crate) fn release_state(phase: Phase) -> Option<Value> {
    let r = phase.data().get("release").filter(|v| v.is_object())?;
    Some(json!({
        "phase": phase.id(), "version": r["version"], "tag_on_complete": r["tag_on_complete"] == true,
        "release_notes": r["release_notes"],
        "changelog_entries": r["changelog_entries"].as_array().cloned().unwrap_or_default(),
        "complete": phase.is_complete()
    }))
}

/// Read-only release report. The tag command is data and is never executed.
pub fn release(todo: &Todo, path: &Path, requested: Option<&str>) -> Result<TextOutput> {
    use crate::validation::{quoted, valid_tag};
    let phases: Vec<_> = todo
        .phases()
        .filter(|p| p.data().get("release").is_some_and(Value::is_object))
        .collect();
    let Some(last) = phases.last() else {
        return Ok(TextOutput::failure(
            "Error: no phase in this file has a release object".into(),
        ));
    };
    let phase = if let Some(id) = requested {
        let Some(found) = phases.iter().find(|p| p.id() == Some(id)) else {
            let known = phases
                .iter()
                .filter_map(|p| p.id())
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(TextOutput::failure(format!(
                "Error: phase {id} has no release object. Phases that do: {known}"
            )));
        };
        found
    } else {
        last
    };
    let mut state = release_state(*phase).unwrap();
    let version = state["version"].as_str().unwrap_or_default();
    if !version.is_empty() && !valid_tag(version) {
        let id = phase.id().unwrap_or_default();
        return Ok(TextOutput::failure(format!(
            "Error: phase {id} release.version {} is not a valid git tag name",
            quoted(version)
        )));
    }
    let resolved = path.canonicalize().map_err(crate::Error::io(path))?;
    let root = crate::sys::display_path(resolved.parent().unwrap_or(&resolved));
    state["tag_command"] = json!([
        "git",
        "-C",
        root,
        "tag",
        "-a",
        "-m",
        "<message>",
        "--",
        version
    ]);
    Ok(TextOutput {
        text: serde_json::to_string_pretty(&state).unwrap(),
        exit_code: u8::from(!phase.is_complete()),
    })
}

/// Local sidebar including the nearest TKRun state. Hub callers supply run
/// state directly to sidebar_payload so a slug is never treated as a path.
pub fn sidebar(path: impl AsRef<Path>, width: i32, height: i32) -> Result<Output> {
    crate::sidebar::from_path(path, width, height).map(ok)
}

/// When work was planned and when it happened. Information only: none of it gates a task.
const TIMES: [&str; 5] = [
    "planned_start",
    "estimate_minutes",
    "due",
    "started_at",
    "completed_at",
];

fn copy(from: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some((key.to_string(), from.get(*key)?.clone())))
        .collect()
}

/// A field as it is in the file, or null.
fn raw(from: &Map<String, Value>, key: &str) -> Value {
    from.get(key).cloned().unwrap_or_default()
}

fn title(from: &Map<String, Value>) -> Value {
    from.get("title").cloned().unwrap_or_else(|| "".into())
}

fn id(task: &Task) -> Value {
    raw(task.data(), "id")
}

/// The task fields an agent consumes, with its claim and the provider and model to run it on.
/// `agent` is the resolved tier, which replaces the task's own field.
pub fn task_summary(task: Task, tiers: &Tiers) -> Map<String, Value> {
    let data = task.data();
    let mut out = copy(
        data,
        &[
            "id",
            "title",
            "status",
            "goal",
            "touches",
            "success",
            "tests",
            "prerequisites",
            "parallel_group",
        ],
    );
    out.extend(copy(data, &TIMES));
    out.extend(copy(data, &["complexity", "agent"]));
    let claimed = task.claimed_by().is_some_and(|holder| !holder.is_empty());
    if claimed && task.status() == Some(Status::InProgress) {
        for key in ["claimed_by", "claimed_at", "lease_expires_at"] {
            out.insert(key.into(), raw(data, key));
        }
        out.insert("lease_expired".into(), task.lease_expired().into());
    }
    out.extend(tiers.resolve_task(task));
    out
}

fn summaries(tasks: &[Task], tiers: &Tiers) -> Value {
    tasks.iter().map(|t| task_summary(*t, tiers)).collect()
}

fn blocked(todo: &Todo) -> Value {
    blocked_tasks(todo)
        .iter()
        .map(|(t, why)| json!({"id": id(t), "title": title(t.data()), "blocked_by": why}))
        .collect()
}

pub fn ready(todo: &Todo, tiers: &Tiers, disjoint: bool) -> Output {
    ready_with_selection(todo, tiers, disjoint).0
}

/// Consumers showing all ready tasks can also mark the safe set without
/// running the conflict and scheduling passes a second time.
pub fn ready_with_selection<'a>(
    todo: &'a Todo,
    tiers: &Tiers,
    disjoint: bool,
) -> (Output, Vec<Task<'a>>) {
    let ready = ready_tasks(todo);
    let running = in_progress_tasks(todo);
    let (selected, deferred) = disjoint_tasks(&ready, &running);
    let conflicts = touch_conflicts(&[&ready[..], &running[..]].concat());
    let listed = if disjoint { &selected } else { &ready };

    let deferred: Value = deferred
        .iter()
        .map(|d| {
            let with: Value = d.conflicts_with.iter().map(id).collect();
            json!({"id": id(&d.task), "title": title(d.task.data()), "conflicts_with": with})
        })
        .collect();
    let conflicts: Value = conflicts
        .iter()
        .map(|c| json!({"a": id(&c.a), "b": id(&c.b), "paths": c.paths}))
        .collect();
    let output = Output {
        json: json!({
            "ready": summaries(listed, tiers),
            "disjoint": disjoint,
            "deferred": deferred,
            "conflicts": conflicts,
            "in_progress": summaries(&running, tiers),
            "blocked": blocked(todo),
        }),
        exit_code: (listed.is_empty() && running.is_empty()).into(),
    };
    (output, selected)
}

/// Review rows in document order, including the criteria the human checks.
pub fn look_queue(todo: &Todo) -> Output {
    let rows: Vec<_> = todo.tasks()
        .filter(|(_, t)| t.status() == Some(Status::NeedsHumanLook))
        .map(|(p,t)|json!({
            "id": t.id().unwrap_or_default(), "title": t.title().unwrap_or_default(),
            "phase": p.id(),
            "note": t.data().get("human_look").and_then(Value::as_str).unwrap_or_default(),
            "goal": t.goal().unwrap_or_default(),
            "success": t.data().get("success").and_then(Value::as_array).map_or(&[][..],Vec::as_slice)
        })).collect();
    ok(json!({"queue":rows}))
}

/// `resume: false` is `--no-resume`.
pub fn next(todo: &Todo, tiers: &Tiers, owner: &str, resume: bool, disjoint: bool) -> Output {
    match find_next(todo, owner, resume, disjoint) {
        None => Output {
            json: json!({"task": null, "blocked": blocked(todo)}),
            exit_code: 1,
        },
        Some(task) => ok(json!({
            "task": task_summary(task, tiers),
            "resumed": task.status() == Some(Status::InProgress),
        })),
    }
}

pub fn list(todo: &Todo) -> Output {
    // Trimmed on purpose: this is the overview, `ready` has the whole task.
    let row = |data: &Map<String, Value>| {
        let mut out = Map::new();
        out.insert("id".into(), raw(data, "id"));
        out.insert("title".into(), title(data));
        out
    };
    let phases: Value = todo
        .phases()
        .map(|phase| {
            let mut out = row(phase.data());
            out.insert("complete".into(), phase.is_complete().into());
            out.extend(copy(phase.data(), &TIMES));
            let tasks = phase.tasks().map(|task| {
                let mut out = row(task.data());
                out.insert("status".into(), raw(task.data(), "status"));
                out.extend(copy(task.data(), &TIMES));
                out
            });
            out.insert("tasks".into(), tasks.collect());
            out
        })
        .collect();
    let summary: Map<String, Value> = Status::ALL
        .iter()
        .map(|status| {
            let count = todo.tasks().filter(|(_, t)| t.status() == Some(*status));
            (status.as_str().to_string(), count.count().into())
        })
        .collect();
    ok(json!({"phases": phases, "summary": summary}))
}

pub fn deps(todo: &Todo, task_id: &str) -> Output {
    let Some((phase, task)) = find_task(todo, task_id) else {
        return Output {
            json: json!({"error": format!("task {task_id} not found")}),
            exit_code: 1,
        };
    };
    let status_of = |id: &str| match find_task(todo, id) {
        Some((_, t)) => raw(t.data(), "status"),
        None => "unknown".into(),
    };
    let prerequisites: Value = task
        .prerequisites()
        .iter()
        .map(|p| json!({"id": p, "status": status_of(p)}))
        .collect();
    let complete = complete_phase_ids(todo);
    let phase_prerequisites: Value = phase
        .prerequisites()
        .iter()
        .map(|p| json!({"id": p, "complete": complete.contains(p)}))
        .collect();
    let unblocks: Value = todo
        .tasks()
        .filter(|(_, t)| t.prerequisites().contains(&task_id))
        .map(|(_, t)| {
            json!({"id": id(&t), "title": title(t.data()), "status": raw(t.data(), "status")})
        })
        .collect();
    ok(json!({
        "id": id(&task),
        "title": title(task.data()),
        "status": raw(task.data(), "status"),
        "phase": raw(phase.data(), "id"),
        "prerequisites": prerequisites,
        "phase_prerequisites": phase_prerequisites,
        "unblocks": unblocks,
        "blocked_by": blockers_for(todo, phase, task),
    }))
}

pub fn parallel(todo: &Todo, tiers: &Tiers) -> Output {
    let ready: Vec<_> = ready_tasks(todo).into_iter().map(Task::id).collect();
    let groups: Map<String, Value> = parallel_groups(todo)
        .into_iter()
        .map(|(name, tasks)| {
            let members = tasks.into_iter().map(|task| {
                let mut out = task_summary(task, tiers);
                out.insert("ready".into(), ready.contains(&task.id()).into());
                out
            });
            (name.to_string(), members.collect())
        })
        .collect();
    ok(groups.into())
}

/// The last `limit` events, all of them for 0, of one task or of every task.
pub fn history(todo_path: impl AsRef<Path>, task_id: Option<&str>, limit: usize) -> Result<Output> {
    let mut events = read_events(&todo_path)?;
    if let Some(wanted) = task_id {
        events.retain(|e| e.get("task").and_then(Value::as_str) == Some(wanted));
    }
    if limit > 0 {
        events.drain(..events.len().saturating_sub(limit));
    }
    let path = tidy(&events_path(todo_path));
    Ok(ok(
        json!({"path": path.to_string_lossy(), "events": events}),
    ))
}
