use super::{Action, Outcome, Retirement};
use crate::{
    events::env_get,
    schedule::{blockers_for, find_task, ready_tasks},
    utc_now, Status, Task, TextOutput, Todo,
};
use chrono::{SecondsFormat, TimeDelta, Utc};
use serde_json::{json, Map, Value};
use std::path::Path;

type Object = Map<String, Value>;

// Use IDs instead of indexing raw arrays with positions from the model:
// its iterators skip malformed entries.
pub(super) fn task_mut<'a>(todo: &'a mut Todo, id: &str) -> &'a mut Object {
    todo.data_mut()["phases"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter_map(|p| p.get_mut("tasks")?.as_array_mut())
        .flatten()
        .find(|t| t["id"] == id)
        .unwrap()
        .as_object_mut()
        .unwrap()
}

fn set_status<'a>(
    todo: &'a mut Todo,
    id: &str,
    status: Status,
    moved_to: Option<&str>,
) -> &'a mut Object {
    let task = task_mut(todo, id);
    let now = utc_now();
    let claimed = task
        .get("claimed_at")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    task.insert("status".into(), status.as_str().into());
    if status != Status::InProgress {
        for key in ["claimed_by", "claimed_at", "lease_expires_at"] {
            task.shift_remove(key);
        }
    }
    if let Some(to) = moved_to.filter(|v| !v.is_empty()) {
        task.insert("moved_to".into(), to.into());
    }
    // Refreshing a lease and clearing a review preserve the first actual times.
    if status == Status::Pending {
        task.shift_remove("started_at");
        task.shift_remove("completed_at");
    } else if claimed.is_some() || status == Status::InProgress {
        task.entry("started_at")
            .or_insert_with(|| claimed.unwrap_or_else(|| now.clone()).into());
    }
    if status.satisfies_prerequisite() {
        task.entry("completed_at")
            .or_insert_with(|| now.clone().into());
    }
    task.insert("updated_at".into(), now.into());
    task
}

fn lease_times(lease: Option<i64>) -> Option<(String, String)> {
    let minutes = lease
        .filter(|n| *n != 0)
        .or_else(|| {
            env_get("LEASE_MINUTES")?
                .trim()
                .parse()
                .ok()
                .filter(|n: &i64| *n > 0)
        })
        .unwrap_or(60);
    let now = Utc::now();
    let end = now.checked_add_signed(TimeDelta::try_minutes(minutes)?)?;
    Some((
        now.to_rfc3339_opts(SecondsFormat::Secs, true),
        end.to_rfc3339_opts(SecondsFormat::Secs, true),
    ))
}

fn start_refusal(id: &str, task: Task) -> Option<String> {
    let reason = match task.status()? {
        Status::Done => "is already done. Use reset to reopen it.".into(),
        Status::NeedsHumanLook => {
            "is waiting for a human look. Use look-clear, or look-clear --reject to reopen it."
                .into()
        }
        s @ (Status::Cancelled | Status::Moved) => {
            format!("is {}. Use reset to reopen it.", s.as_str())
        }
        _ => return None,
    };
    Some(format!("task {id} {reason}"))
}

pub(super) fn apply(
    todo: &mut Todo,
    path: &Path,
    id: &str,
    owner: &str,
    action: &Action,
) -> Outcome {
    use Action::*;
    let Some((phase, task)) = find_task(todo, id) else {
        return Outcome::refuse(format!("task {id} not found"));
    };
    let previous = task.data().get("status").cloned().unwrap_or(Value::Null);
    let was = previous.as_str().unwrap_or("None");
    let holder = task.claimed_by().map(String::from);
    let held = was == "in_progress" && !task.claimable_by(owner);
    let until = task.lease_expires_at().unwrap_or_default();
    let by = holder.as_deref().unwrap_or_default();
    let blocked = || blockers_for(todo, phase, task).join(", ");
    let live = format!("task {id} is held by {by} until {until}");
    let event = |verb: &str, to: &str| json!({"event":verb,"task":id,"owner":owner,"from":previous,"to":to});
    match action {
        Start {
            force, lease, json, ..
        } => {
            if let Some(reason) = start_refusal(id, task) {
                return Outcome::refuse(reason);
            }
            // Force only overrides prerequisites on start. A lease always wins.
            if held {
                return Outcome::refuse(format!(
                    "{live}.\nWait for the lease to lapse, or `reset` it if that agent is gone."
                ));
            }
            let refreshed = was == "in_progress" && by == owner;
            let stolen = if was == "in_progress" && !refreshed {
                holder.as_deref()
            } else {
                None
            };
            let blocked = blocked();
            if !blocked.is_empty() && !force {
                return Outcome::refuse(format!("task {id} is blocked by: {blocked}\nFinish those first, or pass --force to override."));
            }
            let Some((now, expires)) = lease_times(*lease) else {
                return Outcome::refuse("lease is out of range");
            };
            let task = set_status(todo, id, crate::Status::InProgress, None);
            task.insert("claimed_by".into(), owner.into());
            task.insert("claimed_at".into(), now.into());
            task.insert("lease_expires_at".into(), json!(expires));
            let mut entry = event("start", "in_progress");
            entry["lease_expires_at"] = json!(expires);
            entry["stolen_from"] = json!(stolen);
            let mut lines = vec![];
            if !blocked.is_empty() {
                entry["forced"] = true.into();
                lines.push(format!(
                    "Warning: starting {id} with unmet prerequisites: {blocked}"
                ));
            }
            if *json {
                return Outcome::machine(
                    lines,
                    entry,
                    json!({
                        "task": id, "owner": owner, "lease_expires_at": expires,
                        "refreshed": refreshed, "stolen_from": stolen
                    }),
                );
            } else {
                if let Some(old) = stolen.filter(|s| !s.is_empty()) {
                    lines.push(format!(
                        "! Reclaimed {id} from {old} — their lease had expired."
                    ));
                }
                let verb = if refreshed {
                    "lease refreshed"
                } else {
                    "started"
                };
                lines.push(format!(
                    "► Task {id} {verb} by {owner}, lease to {expires}."
                ));
            }
            Outcome::changed(lines.join("\n"), entry)
        }
        Done { force, .. } | LookDefer { force, .. } => {
            if was == "done" {
                return Outcome {
                    output: TextOutput::success(format!("Task {id} is already done.")),
                    event: None,
                    #[cfg(feature = "hub")]
                    payload: None,
                };
            }
            let defer = matches!(action, LookDefer { .. });
            if defer && matches!(was, "cancelled" | "moved") {
                return Outcome::refuse(format!(
                    "task {id} is {was}. Use reset to reopen it first."
                ));
            }
            if held && !force {
                let (reason, verb) = if defer {
                    (live, "defer")
                } else {
                    (format!("task {id} is held by {by}"), "finish")
                };
                return Outcome::refuse(format!(
                    "{reason}, not {owner}.\nPass --force to {verb} someone else's claim."
                ));
            }
            let blocked = blocked();
            if !blocked.is_empty() && !force {
                let verb = if defer { "defer it" } else { "mark it done" };
                return Outcome::refuse(format!(
                    "task {id} has unmet prerequisites: {blocked}\nPass --force to {verb} anyway."
                ));
            }
            match action {
                LookDefer { note, .. } => {
                    let task = set_status(todo, id, crate::Status::NeedsHumanLook, None);
                    if let Some(n) = note.as_deref().filter(|s| !s.is_empty()) {
                        task.insert("human_look".into(), n.into());
                    }
                    task.entry("human_look").or_insert(json!(""));
                    let mut entry = event("look_defer", "needs_human_look");
                    entry["note"] = json!(note);
                    if held || !blocked.is_empty() {
                        entry["forced"] = true.into();
                    }
                    Outcome::changed(
                        format!("◐ Task {id} queued for a human look (was {was})."),
                        entry,
                    )
                }
                Done {
                    changelog, json, ..
                } => {
                    let mut entry = event("done", "done");
                    entry["changelog"] = json!(changelog);
                    finish(todo, path, id, entry, &blocked, *json)
                }
                _ => unreachable!(),
            }
        }
        LookClear { reject, .. } => {
            if was != "needs_human_look" {
                return Outcome::refuse(format!("task {id} is {was}, not needs_human_look"));
            }
            let (target, icon) = if *reject {
                (crate::Status::Pending, "·")
            } else {
                (crate::Status::Done, "✓")
            };
            set_status(todo, id, target, None).shift_remove("human_look");
            let to = target.as_str();
            Outcome::changed(
                format!("{icon} Task {id} cleared: {to}."),
                event("look_clear", to),
            )
        }
        Reset { .. } => {
            set_status(todo, id, crate::Status::Pending, None);
            let suffix = if by.is_empty() {
                String::new()
            } else {
                format!(", releasing {by}'s claim")
            };
            let mut entry = event("reset", "pending");
            entry["released_claim"] = json!(holder);
            Outcome::changed(
                format!("· Task {id} reset to pending (was {was}){suffix}."),
                entry,
            )
        }
        Status {
            status,
            moved_to,
            force,
            ..
        } => {
            if let Some(to) = moved_to.as_deref().filter(|s| !s.is_empty()) {
                if find_task(todo, to).is_none() {
                    return Outcome::refuse(format!("moved_to target {to} does not exist"));
                }
            }
            if held && !force {
                return Outcome::refuse(format!(
                    "{live}, not {owner}.\nPass --force to retire someone else's claim."
                ));
            }
            let (target, icon) = match status {
                Retirement::Moved => (crate::Status::Moved, "→"),
                Retirement::Cancelled => (crate::Status::Cancelled, "✗"),
            };
            set_status(todo, id, target, moved_to.as_deref());
            let to = target.as_str();
            let mut entry = event("status", to);
            entry["moved_to"] = json!(moved_to);
            entry["released_claim"] = json!(holder);
            if held {
                entry["forced"] = true.into();
            }
            Outcome::changed(format!("{icon} Task {id}: {was} → {to}"), entry)
        }
        _ => unreachable!(),
    }
}

fn collect_changelog(todo: &mut Todo, pid: &str, line: &str) -> Option<String> {
    let phases = todo.data_mut()["phases"].as_array_mut()?;
    let index = phases
        .iter()
        .position(|p| p["id"] == pid && p["release"].is_object())
        .or_else(|| phases.iter().rposition(|p| p["release"].is_object()))?;
    let phase = &mut phases[index];
    let lines = phase["release"]
        .as_object_mut()?
        .entry("changelog_entries")
        .or_insert_with(|| json!([]))
        .as_array_mut()?;
    if !lines.iter().any(|v| v == line) {
        lines.push(line.into());
    }
    phase["id"].as_str().map(String::from)
}

fn finish(
    todo: &mut Todo,
    path: &Path,
    id: &str,
    mut event: Value,
    blocked: &str,
    machine: bool,
) -> Outcome {
    let pid = find_task(todo, id)
        .unwrap()
        .0
        .id()
        .unwrap_or_default()
        .to_owned();
    if event["changelog"].as_str().is_some_and(|s| !s.is_empty()) {
        task_mut(todo, id).insert("changelog".into(), event["changelog"].clone());
    }
    let task = set_status(todo, id, Status::Done, None);
    let line = task
        .get("changelog")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let filed = if line.is_empty() {
        None
    } else {
        collect_changelog(todo, &pid, &line)
    };
    event["filed_under"] = json!(filed);
    let phase = find_task(todo, id).unwrap().0;
    let complete = phase.is_complete();
    if complete {
        event["phase_complete"] = true.into();
    }
    let mut lines = Vec::new();
    if !blocked.is_empty() {
        event["forced"] = true.into();
        lines.push(format!("Warning: unmet prerequisites: {blocked} (forced)"));
    }
    let release = phase
        .data()
        .get("release")
        .filter(|r| complete && r.is_object());
    let ready = release.is_some_and(|r| r["tag_on_complete"] == true);
    let unblocked: Vec<_> = ready_tasks(todo)
        .into_iter()
        .filter(|t| t.prerequisites().contains(&id))
        .map(|t| (t.id().unwrap_or_default(), t.title().unwrap_or_default()))
        .collect();
    if machine {
        let tasks: Vec<_> = unblocked
            .iter()
            .map(|(id, title)| json!({"id":id,"title":title}))
            .collect();
        let state = release.and_then(|_| crate::commands::release_state(phase));
        return Outcome::machine(
            lines,
            event,
            json!({
                "task": id, "unblocked": tasks, "changelog_filed_under": filed,
                "phase": pid, "phase_complete": complete, "release_ready": ready, "release": state
            }),
        );
    } else {
        lines.push(format!("✓ Task {id} marked as done."));
        if let Some(target) = filed {
            lines.push(format!("  Changelog entry filed under phase {target}."));
        }
        if !unblocked.is_empty() {
            lines.push("\nUnblocked tasks:".into());
            for (id, title) in unblocked {
                lines.push(format!("  → {id} — {title}"));
            }
        }
        if complete {
            lines.push(format!("\nPhase {pid} is complete."));
            if ready {
                let version = release.unwrap()["version"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("?");
                lines.push(format!(
                    "  Release {version} is ready to tag:\n    tidetable release {} {pid} --tag",
                    path.display()
                ));
            }
        }
    }
    Outcome::changed(lines.join("\n"), event)
}
