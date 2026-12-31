//! Hub-only preconditions and response shapes around the same in-memory transitions as the CLI.
use super::{
    add::{Fields, NewPhase, NewTask, Placement},
    transition, Action, Outcome, Retirement, Target,
};
use crate::{
    agents::Tiers,
    commands, events,
    hub::{disk, error, internal, sessions, string, text, yes, Api, Failure, Worker, WRITER},
    json::with_suffix,
    schedule::{default_owner, find_task},
    utc_now, validation, FileLock, Todo,
};
use serde_json::{json, Value};
use std::{fs::OpenOptions, path::Path};

fn failed() -> Failure {
    error(503, "the hub could not write its files; nothing was saved")
}

fn commit(
    path: &Path,
    todo: &Todo,
    mut event: Value,
    b: &Value,
    owner: &str,
    worker: Option<&Worker>,
) -> Api<()> {
    event["owner"] = owner.into();
    if let Some(w) = worker {
        event["actor"] = json!(w.actor);
        event["worker"] = json!(w.owner);
        if yes(&b["force"]) {
            event["forced"] = true.into();
            event["reason"] = json!(b["reason"].as_str().unwrap_or_default().trim());
            event["outcome"] = "applied".into();
        }
    }
    for key in ["repo", "branch", "agent"] {
        if text(b, &[key]).is_some() {
            event[key] = b[key].clone()
        }
    }
    let entry = events::event(
        event["event"].as_str().unwrap(),
        event
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k != "event")
            .map(|(k, v)| (k.as_str(), v.clone())),
    );
    // Record the exact pre-append length, including a possibly torn final line.
    let log = events::events_path(path);
    let offset = events::append_line(&log, &entry).map_err(|_| failed())?;
    if todo.save(path).is_err() {
        if let Err(e) = OpenOptions::new()
            .write(true)
            .open(&log)
            .and_then(|f| f.set_len(offset))
        {
            eprintln!("event rollback failed for {}: {e}", log.display())
        }
        return Err(failed());
    }
    Ok(())
}

fn check_base(path: &Path, verb: &str, id: &str, owner: &str, b: &Value, base: usize) -> Api<()> {
    let rows = events::read_events(path).map_err(disk)?;
    let current = rows.len();
    let changes: Vec<Value> = rows
        .iter()
        .skip(base)
        .filter(|e| e.get("task").is_some_and(|v| v == id))
        .map(|e| {
            let mut row = json!({});
            for k in ["at", "event", "owner", "from", "to"] {
                if let Some(v) = e.get(k).filter(|v| !v.is_null()) {
                    row[k] = v.clone()
                }
            }
            row
        })
        .collect();
    if current >= base && changes.is_empty() {
        return Ok(());
    }
    let mut request = b.clone();
    if verb != "edit" {
        request.as_object_mut().unwrap().retain(|_, v| !v.is_null())
    }
    let conflict = json!({"at":utc_now(),"route":verb,"task":id,"owner":owner,"base":base,"current":current,"changed_by":changes,"request":request});
    let _ = events::append_line(
        &with_suffix(path, ".conflicts.jsonl"),
        conflict.as_object().unwrap(),
    );
    Err((
        409,
        json!({"conflict":true,"task":id,"base":base,"current":current}),
    ))
}

pub(crate) fn write(
    path: &Path,
    db: &Path,
    slug: &str,
    verb: &str,
    b: &Value,
    worker: Option<&Worker>,
) -> Api {
    let owner = text(b, &["owner", "actor"]).unwrap_or_else(default_owner);
    let base = text(b, &["base"])
        .map(|v| v.parse::<usize>())
        .transpose()
        .map_err(|_| {
            error(
                400,
                "base must be a non-negative integer (GET /api/<slug>/base)",
            )
        })?;
    if worker.is_some() && yes(&b["force"]) {
        if !matches!(verb, "start" | "done" | "reset" | "status" | "look-defer") {
            return Err(error(400, "Force is not supported for this operation"));
        }
        if b["reason"].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(error(400, "Force requires a nonempty reason"));
        }
    }
    if verb == "heartbeat" {
        let agent = text(b, &["agent_id", "owner", "agent"]).unwrap_or_else(default_owner);
        if b["agent_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.trim().is_empty())
        {
            return Err(error(400, "missing agent_id"));
        }
        return Ok(
            json!({"session":sessions::update(db,slug,&agent,b,text(b,&["lease_expires_at"]),false)?}),
        );
    }
    let _writer = WRITER.write().map_err(internal)?;
    let _lock = FileLock::acquire(path).map_err(disk)?;
    let mut todo = Todo::load(path).map_err(disk)?;
    if matches!(verb, "add" | "add-phase") {
        let (payload, event) = create(&mut todo, path, verb, b)?;
        commit(path, &todo, event, b, &owner, worker)?;
        return Ok(payload);
    }
    let id = text(b, &["task", "task_id", "id"]).ok_or_else(|| error(400, "missing task=<id>"))?;
    let id = id.as_str();
    if verb == "reset" && base.is_none() {
        return Err(error(
            428,
            "reset needs base=<event count> (GET /api/<slug>/base when you decide)",
        ));
    }
    let force = yes(&b["force"]);
    let target = Target::new(id, Some(&owner));
    let action = match verb {
        "start" => Action::Start {
            target,
            force,
            json: true,
            lease: text(b, &["lease", "lease_minutes"])
                .and_then(|s| s.parse().ok())
                .filter(|n| *n > 0),
        },
        "done" => Action::Done {
            target,
            force,
            json: true,
            changelog: b.get("changelog").filter(|v| !v.is_null()).map(string),
        },
        "look-clear" => Action::LookClear {
            target,
            reject: yes(&b["reject"]),
        },
        "look-defer" => Action::LookDefer {
            target,
            force,
            note: text(b, &["note"]),
        },
        "reset" => Action::Reset { target, force },
        "status" => {
            let status = match text(b, &["status", "to"]).as_deref() {
                Some("moved") => Retirement::Moved,
                Some("cancelled") => Retirement::Cancelled,
                None => return Err(error(400, "missing status")),
                Some(s) => {
                    let message = format!(
                        "status only retires a task (cancelled or moved), not '{s}'. \
                         Use start, done, look-defer, look-clear or reset."
                    );
                    return Err(error(400, message));
                }
            };
            let moved_to = text(b, &["moved_to", "movedTo"]);
            if matches!(status, Retirement::Moved) && moved_to.is_none() {
                return Err(error(
                    400,
                    "--moved-to is required when setting status to moved",
                ));
            }
            Action::Status {
                target,
                status,
                moved_to,
                force,
            }
        }
        "move" => {
            if let Some(n) = base {
                check_base(path, verb, id, &owner, b, n)?;
            }
            let phase = opt(b, &["phase", "phase_id"], &[])?;
            let result = placement(b)?
                .reorder(&mut todo, id, phase.as_deref())
                .map_err(|msg| error(if msg.ends_with("not found") { 404 } else { 400 }, msg))?;
            let mut event = result.clone();
            event["event"] = json!("move");
            commit(path, &todo, event, b, &owner, worker)?;
            return Ok(result);
        }
        "edit" => return edit(&mut todo, path, id, b, &owner, base, worker),
        _ => return Err(error(404, "not found")),
    };
    let (phase, task) =
        find_task(&todo, id).ok_or_else(|| error(404, format!("task {id} not found")))?;
    let was = task
        .data()
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("None");
    // Retries are idempotent even when the client still has its original base.
    match (verb, was) {
        ("done", "done") => {
            return Ok(json!({
                "task": id, "already_done": true, "unblocked": [],
                "changelog_filed_under": null, "phase": phase.id(),
                "phase_complete": phase.is_complete(), "release_ready": false,
                "release": commands::release_state(phase)
            }))
        }
        ("look-defer", "done") => {
            return Ok(json!({"task":id,"already_done":true,"from":was,"to":was}))
        }
        ("look-clear", s) if s != "needs_human_look" => {
            return Err(error(
                409,
                format!("task {id} is {was}, not needs_human_look"),
            ))
        }
        _ => {}
    }
    if let Action::Status {
        moved_to: Some(to), ..
    } = &action
    {
        if find_task(&todo, to).is_none() {
            return Err(error(404, format!("moved_to target {to} does not exist")));
        }
    }
    if let Some(n) = base {
        check_base(path, verb, id, &owner, b, n)?
    }
    let previous_holder = task.claimed_by().map(str::to_owned);
    let expired = task.lease_expired();
    if worker.is_none()
        && force
        && !expired
        && verb != "start"
        && task.claimed_by().is_some_and(|s| s.starts_with("worker:"))
    {
        return Err(error(
            409,
            "Recover a bound claim with a Maintainer credential.",
        ));
    }
    if let Some(w) = worker {
        let recovery = verb == "reset" && w.maintainer && force;
        if matches!(verb, "done" | "look-defer" | "reset" | "status") && !recovery {
            if was == "in_progress" {
                if expired || task.claimed_by().is_none_or(str::is_empty) {
                    return Err(error(
                        409,
                        "Claim expired. Start the task again before changing it.",
                    ));
                }
                if task.claimed_by() != Some(owner.as_str()) {
                    return Err(error(
                        409,
                        "Another worker holds this task. Recover it with a Maintainer reset.",
                    ));
                }
            } else if !w.maintainer {
                return Err(error(
                    409,
                    "Start the task first. This operation requires your live claim.",
                ));
            }
        }
    }
    if !force && was == "in_progress" && !task.claimable_by(&owner) {
        let by = task.claimed_by().unwrap_or_default();
        let held = format!(
            "task {id} is held by {by} until {}",
            task.lease_expires_at().unwrap_or_default()
        );
        match verb {
            "reset" | "status" => return Err(error(409, format!("{held}; {verb} refused."))),
            "look-defer" => {
                return Err(error(
                    409,
                    format!("{held}; pass force to defer someone else's claim."),
                ))
            }
            _ => {}
        }
    }
    let out = transition::apply(&mut todo, path, id, &owner, &action);
    let Some(mut event) = out.event else {
        let msg = reason(&out);
        let code = if msg.contains("unmet prerequisites") || msg.contains("blocked by:") {
            422
        } else {
            409
        };
        return Err(error(code, msg));
    };
    let mut payload = out
        .payload
        .unwrap_or_else(|| json!({"task":id,"from":event["from"],"to":event["to"]}));
    match verb {
        "look-defer" => {
            payload["note"] = find_task(&todo, id).unwrap().1.data()["human_look"].clone()
        }
        "reset" => payload["released_claim"] = event["released_claim"].clone(),
        "status" => payload["moved_to"] = event["moved_to"].clone(),
        _ => {}
    }
    if worker.is_some() {
        if let Some(previous) = &previous_holder {
            event["previous_holder"] = json!(previous);
        }
        if verb == "start" && expired {
            payload["refreshed"] = false.into();
        }
    }
    commit(path, &todo, event, b, &owner, worker)?;
    if worker.is_some() {
        if let Some(previous) = previous_holder.as_deref() {
            if verb != "start" || previous != owner {
                let _ = sessions::update(db, slug, previous, b, None, true);
            }
        }
    } else if matches!(verb, "done" | "reset") {
        let _ = sessions::update(db, slug, &owner, &json!({}), None, true);
    }
    if verb == "start" {
        let _ = sessions::update(
            db,
            slug,
            &owner,
            b,
            text(&payload, &["lease_expires_at"]),
            false,
        );
    }
    Ok(payload)
}

fn reason(out: &Outcome) -> &str {
    out.output
        .text
        .trim_start_matches("Error: ")
        .lines()
        .next()
        .unwrap_or_default()
}

const TIERS: &[&str] = &[
    "basic_dev_agent",
    "mid_dev_agent",
    "pro_dev_agent",
    "flagship",
];
const LEVELS: &[&str] = &["Low", "Medium", "High", "Very High"];
fn opt(b: &Value, keys: &[&str], choices: &[&str]) -> Api<Option<String>> {
    for k in keys {
        if b[k].is_null() || b[k] == "" {
            continue;
        }
        let s = b[k]
            .as_str()
            .ok_or_else(|| error(400, format!("{k} must be a string")))?;
        if !choices.is_empty() && !choices.contains(&s) {
            return Err(error(400, format!("invalid {k}: {s}")));
        }
        return Ok(Some(s.into()));
    }
    Ok(None)
}

fn list(b: &Value, keys: &[&str]) -> Api<Vec<String>> {
    for k in keys {
        if b[k].is_null() || b[k] == "" {
            continue;
        }
        if let Some(s) = b[k].as_str() {
            return Ok(vec![s.into()]);
        }
        return serde_json::from_value(b[k].clone())
            .map_err(|_| error(400, format!("{k} must be a list of strings")));
    }
    Ok(vec![])
}

fn schedule(b: &Value, verb: &str) -> Api<Value> {
    let mut out = json!({});
    let mut problems = vec![];
    for k in [
        "planned_start",
        "due",
        "started_at",
        "completed_at",
        "estimate_minutes",
    ] {
        if (k == "estimate_minutes" && verb == "add-phase")
            || (matches!(k, "started_at" | "completed_at") && verb != "edit")
        {
            continue;
        }
        let Some(v) = b.get(k) else { continue };
        out[k] = v.clone();
        if v.is_null() {
            continue;
        }
        if k == "estimate_minutes" {
            if v.as_u64().is_none_or(|n| n == 0) {
                problems.push(format!(
                    "{k} {} is not a positive whole number",
                    validation::repr(v)
                ))
            }
        } else if !v.as_str().is_some_and(|s| {
            crate::time::parse_ts(s).is_some()
                && (s.len() == 10
                    || (s.as_bytes().get(10) == Some(&b'T')
                        && (s.ends_with('Z')
                            || s.get(11..).is_some_and(|t| t.contains(['+', '-'])))))
        }) {
            problems.push(format!(
                "{k} {} is not a date or a zoned timestamp",
                validation::repr(v)
            ))
        }
    }
    if !problems.is_empty() {
        return Err(error(400, problems.join("; ")));
    }
    Ok(out)
}

fn placement(b: &Value) -> Api<Placement> {
    Ok(Placement {
        before: opt(b, &["before"], &[])?,
        after: opt(b, &["after"], &[])?,
        position: opt(b, &["position"], &[])?,
        next: yes(&b["next"]),
    })
}

fn create(todo: &mut Todo, path: &Path, verb: &str, b: &Value) -> Api<(Value, Value)> {
    let mut place = Placement::default();
    let phase = if verb == "add" {
        place = placement(b)?;
        opt(b, &["phase", "phase_id"], &[])?.or_else(|| {
            (place.before.is_some()
                || place.after.is_some()
                || place.next
                || place.position.is_some())
            .then(String::new)
        })
    } else {
        text(b, &["phase", "phase_id", "id"])
    }
    .ok_or_else(|| error(400, "missing phase=<id>"))?;
    let title = text(b, &["title"]).ok_or_else(|| error(400, "missing title"))?;
    let dates = schedule(b, verb)?;
    let fields = Fields {
        title,
        goal: opt(b, &["goal"], &[])?.unwrap_or_default(),
        prereq: list(b, &["prerequisites", "prereq"])?,
        planned_start: text(&dates, &["planned_start"]),
        due: text(&dates, &["due"]),
    };
    let result = if verb == "add-phase" {
        let new = NewPhase {
            phase: phase.clone(),
            fields,
            after: text(b, &["after"]),
            before: text(b, &["before"]),
        };
        if let Some(reason) = new
            .refusal()
            .filter(|r| !r.contains("cannot require itself"))
        {
            return Err(error(400, reason.replace(", e.g. 7.2", "")));
        }
        new.apply(todo)
    } else {
        let agent = opt(b, &["tier", "agent_tier", "agentTier"], TIERS)?.or_else(|| {
            b["agent"]
                .as_str()
                .filter(|s| TIERS.contains(s))
                .map(String::from)
        });
        NewTask {
            phase: phase.clone(),
            placement: place,
            fields,
            agent,
            complexity: opt(b, &["complexity"], LEVELS)?.unwrap_or_else(|| "Medium".into()),
            parallel_group: opt(b, &["parallel_group", "parallelGroup"], &[])?,
            touches: list(b, &["touches"])?,
            success: list(b, &["success"])?,
            estimate: None,
        }
        .apply(todo, path)
        .map_err(disk)?
    };
    let Some(event) = result.event else {
        let msg = reason(&result);
        return Err(error(
            if msg.contains("already exists") {
                409
            } else if verb == "add"
                && !msg.ends_with("not found")
                && !msg.ends_with("does not exist")
            {
                400
            } else {
                404
            },
            msg,
        ));
    };
    let payload = if verb == "add-phase" {
        let p = todo.phases().find(|p| p.id() == Some(&phase)).unwrap();
        json!({"phase":p.data(),"id":phase})
    } else {
        let id = event["task"].as_str().unwrap();
        if dates["estimate_minutes"].is_number() {
            transition::task_mut(todo, id)
                .insert("estimate_minutes".into(), dates["estimate_minutes"].clone());
        }
        let parent = find_task(todo, id).and_then(|(p, _)| p.id());
        json!({"id":id,"phase":parent,"task":summary(todo,path,id)?})
    };
    Ok((payload, event))
}

fn summary(todo: &Todo, path: &Path, id: &str) -> Api {
    let tiers = Tiers::resolve(todo, path).map_err(disk)?;
    Ok(Value::Object(commands::task_summary(
        find_task(todo, id).unwrap().1,
        &tiers,
    )))
}

fn edit(
    todo: &mut Todo,
    path: &Path,
    id: &str,
    b: &Value,
    owner: &str,
    base: Option<usize>,
    worker: Option<&Worker>,
) -> Api {
    let mut updates = schedule(b, "edit")?;
    for k in [
        "title",
        "goal",
        "tests",
        "complexity",
        "agent",
        "parallel_group",
    ] {
        let val = b.get(k).or_else(|| {
            if k == "parallel_group" {
                b.get("parallelGroup")
            } else {
                None
            }
        });
        if let Some(v) = val {
            let choices = match k {
                "agent" => TIERS,
                "complexity" => LEVELS,
                _ => &[],
            };
            if !choices.is_empty() && !v.as_str().is_some_and(|s| choices.contains(&s)) {
                return Err(error(
                    400,
                    format!(
                        "invalid {k}: {}",
                        if v.is_null() {
                            "None".into()
                        } else {
                            string(v)
                        }
                    ),
                ));
            }
            if !v.is_null() && !v.is_string() {
                return Err(error(400, format!("{k} must be a string")));
            }
            if k == "title" && text(b, &[k]).is_none() {
                return Err(error(400, "title cannot be empty"));
            }
            updates[k] = v.clone();
        }
    }
    for k in ["touches", "success", "prerequisites"] {
        let alias = if k == "prerequisites" && b.get(k).is_none() {
            "prereq"
        } else {
            k
        };
        if b.get(alias).is_some() {
            updates[k] = json!(list(b, &[alias])?)
        }
    }
    let mut keys = updates
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    if keys.is_empty() {
        return Err(error(400, "nothing to edit; pass at least one field"));
    }
    if find_task(todo, id).is_none() {
        return Err(error(404, format!("task {id} not found")));
    }
    for dep in list(&updates, &["prerequisites"])? {
        if dep == id {
            return Err(error(400, format!("task {id} cannot require itself")));
        }
        if find_task(todo, &dep).is_none() {
            return Err(error(404, format!("prerequisite {dep} does not exist")));
        }
    }
    if let Some(n) = base {
        check_base(path, "edit", id, owner, b, n)?
    }
    let before = validation::semantic_errors(todo);
    let task = transition::task_mut(todo, id);
    for (k, v) in updates.as_object().unwrap() {
        if v.is_null() {
            task.shift_remove(k);
        } else {
            task.insert(k.clone(), v.clone());
        }
    }
    task.insert("updated_at".into(), utc_now().into());
    let introduced = validation::semantic_errors(todo)
        .errors
        .into_iter()
        .filter(|e| !before.errors.contains(e))
        .collect::<Vec<_>>();
    if !introduced.is_empty() {
        return Err(error(422, introduced.join("; ")));
    }
    let result = json!({"task":summary(todo,path,id)?,"changed":keys});
    commit(
        path,
        todo,
        json!({"event":"edit","task":id,"fields":keys}),
        b,
        owner,
        worker,
    )?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_replacement_restores_a_torn_event_log() {
        let root = std::env::temp_dir().join(format!("tt-rollback-{}", std::process::id()));
        let path = root.join("todo.json");
        // A directory cannot be replaced with a regular file on any supported OS.
        std::fs::create_dir_all(&path).unwrap();
        let log = events::events_path(&path);
        let initial = b"{}\n{";
        std::fs::write(&log, initial).unwrap();
        let todo = Todo::from(serde_json::Map::new());
        let err = commit(
            &path,
            &todo,
            json!({"event":"edit"}),
            &json!({}),
            "owner",
            None,
        )
        .unwrap_err();
        assert_eq!(err.0, 503);
        assert_eq!(std::fs::read(log).unwrap(), initial);
        std::fs::remove_dir_all(root).unwrap();
    }
}
