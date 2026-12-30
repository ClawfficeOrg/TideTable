//! Harness sidebar. Keep the JSON shape and section budgets in sync with
//! tidetable/sidebar.py. All scheduling decisions come from schedule.
use crate::{
    runs,
    schedule::{blocked_tasks, disjoint_tasks, in_progress_tasks, ready_tasks},
    Result, Status, Task, Todo,
};
use chrono::{NaiveDateTime, Utc};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path};

const CURRENT: usize = 6;
const CONCURRENT: usize = 4;
const UPCOMING: usize = 5;
const MIN_TREE: usize = 3;
const RESERVED: usize = 22;

fn clip(text: &str, width: usize) -> String {
    let text = text.replace('\n', " ");
    let mut chars = text.char_indices();
    if let Some((cut, _)) = chars.nth(width - 1) {
        if chars.next().is_some() {
            return format!("{}…", &text[..cut]);
        }
    }
    text
}

fn icon(t: Task) -> &'static str {
    match t.status() {
        Some(Status::Done) => "✓",
        Some(Status::InProgress) => "►",
        Some(Status::NeedsHumanLook) => "◐",
        Some(Status::Pending) => "·",
        Some(Status::Cancelled) => "✗",
        Some(Status::Moved) => "→",
        None => "?",
    }
}

fn claim_age(stamp: &str, now: NaiveDateTime) -> Option<String> {
    let then = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M:%SZ").ok()?;
    let minutes = (now - then).num_minutes().max(0);
    Some(match minutes {
        0..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    })
}

fn entry(task: Task, width: usize, now: NaiveDateTime, blocked: &[String]) -> Value {
    let mut row = json!({
        "id":task.id().unwrap_or("?"),"title":clip(task.title().unwrap_or_default(),width),
        "icon":icon(task),"status":task.status().map_or("",Status::as_str)
    });
    // Python's blocked_report exposes only the summary and prerequisite reasons.
    if !blocked.is_empty() {
        row["blocked_by"] = json!(blocked);
        return row;
    }
    if let Some(owner) = task.claimed_by().filter(|s| !s.is_empty()) {
        row["owner"] = owner.into();
        if let Some(age) = task
            .data()
            .get("claimed_at")
            .and_then(Value::as_str)
            .and_then(|s| claim_age(s, now))
        {
            row["age"] = age.into();
        }
    }
    let goal = task
        .goal()
        .unwrap_or_default()
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim();
    if !goal.is_empty() {
        row["goal"] = clip(goal, width).into();
    }
    // Shared panels must never expose the directories of touched files.
    let names: Vec<_> = task
        .touches()
        .into_iter()
        .map(|p| {
            p.trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
        })
        .collect();
    if !names.is_empty() {
        row["touches"] = json!(names);
    }
    row
}

/// A hub or embedder supplies its own run state. Local files use from_path().
pub fn sidebar_payload(todo: &Todo, width: i32, height: i32, run: Option<Value>) -> Value {
    let width = width.max(20) as usize;
    let height = height.max(10) as usize;
    let now = Utc::now().naive_utc();
    let running = in_progress_tasks(todo);
    let ready = ready_tasks(todo);
    let (concurrent, deferred) = disjoint_tasks(&ready, &running);
    let blocked = blocked_tasks(todo);
    let rows = |tasks: &[Task], cap: usize| {
        tasks
            .iter()
            .take(cap)
            .map(|t| entry(*t, width, now, &[]))
            .collect::<Vec<_>>()
    };
    let upcoming: Vec<_> = deferred
        .iter()
        .map(|d| entry(d.task, width, now, &[]))
        .chain(blocked.iter().map(|(t, why)| entry(*t, width, now, why)))
        .take(UPCOMING)
        .collect();

    // The anchor uses all rows before capping and follows document order,
    // even if a different phase holds the first task in numeric ID order.
    let anchors: HashSet<_> = running
        .iter()
        .chain(&ready)
        .map(|t| t.id())
        .chain(blocked.iter().map(|(t, _)| t.id()))
        .collect();
    let phases: Vec<_> = todo.phases().collect();
    let phase = phases
        .iter()
        .copied()
        .find(|p| p.tasks().any(|t| anchors.contains(&t.id())))
        .or_else(|| todo.phases().find(|p| !p.is_complete()))
        .or_else(|| phases.first().copied());
    let room = height.saturating_sub(RESERVED);
    let phase_cap = room.max(MIN_TREE);
    let overall_cap = room.saturating_sub(phases.len()).max(MIN_TREE);
    let tasks = phase.into_iter().flat_map(|p| p.tasks());
    let mut tree = Vec::new();
    let mut more = 0;
    for t in tasks {
        if tree.len() == phase_cap {
            more += 1;
            continue;
        }
        let label = format!(
            "{} — {}",
            t.id().unwrap_or("?"),
            t.title().unwrap_or_default()
        );
        tree.push(format!("[{}] {}", icon(t), clip(&label, width - 4)));
    }
    let overall: Vec<_> = phases
        .iter()
        .take(overall_cap)
        .map(|p| {
            let done = p
                .tasks()
                .filter(|t| t.status() == Some(Status::Done))
                .count();
            let suffix = if p.is_complete() { " (complete)" } else { "" };
            format!(
                "Phase {}: {done}/{} done{suffix}",
                p.id().unwrap_or("?"),
                p.tasks().count()
            )
        })
        .collect();
    json!({
        "current":{"tasks":rows(&running,CURRENT),"more":running.len().saturating_sub(CURRENT)},
        "concurrent":{"tasks":rows(&concurrent,CONCURRENT),"more":concurrent.len().saturating_sub(CONCURRENT),
            "deferred":deferred.len()},
        "upcoming":{"tasks":upcoming,"more":(deferred.len()+blocked.len()).saturating_sub(UPCOMING)},
        "phase":{"id":phase.and_then(|p|p.id()).unwrap_or("?"),
            "title":phase.and_then(|p|p.title()).unwrap_or_default(),"tree":tree,"more":more},
        "overall":{"tree":overall,"more":phases.len().saturating_sub(overall_cap)},
        "run":run
    })
}

pub fn from_path(path: impl AsRef<Path>, width: i32, height: i32) -> Result<Value> {
    let path = path.as_ref();
    let todo = Todo::load(path)?;
    let run = if path.to_string_lossy().starts_with("http")
        || path.to_string_lossy().starts_with("hub:")
    {
        None
    } else {
        path.canonicalize()
            .ok()
            .and_then(|p| runs::find_state(p.parent()?))
    };
    Ok(sidebar_payload(&todo, width, height, run))
}

fn run_rows(run: &Value) -> Vec<String> {
    let date = run["date"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("run");
    let pid = &run["pid"];
    match run["status"].as_str() {
        Some("running") => {
            let mut head = format!("► {date} (pid {pid})");
            if let Some(branch) = run["branch"].as_str().filter(|s| !s.is_empty()) {
                head.push_str(&format!(" on {branch}"));
            }
            let mut rows = vec![head];
            for (key, prefix) in [("deadline", "deadline "), ("last", "")] {
                if let Some(value) = run[key].as_str().filter(|s| !s.is_empty()) {
                    rows.push(format!("  {prefix}{value}"));
                }
            }
            rows
        }
        Some("stale") => vec![format!(
            "· {date} pid {pid} is gone (no END); the worktree may need review"
        )],
        Some(status @ ("stopped" | "killed")) => {
            let signal = if run["kill_requested"] == true {
                "KILL"
            } else {
                "STOP"
            };
            vec![format!("· {date} {status} (sentinel {signal})")]
        }
        Some("finished") => vec![format!("· {date} finished")],
        _ => Vec::new(),
    }
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn task_rows(task: &Value) -> Vec<String> {
    let field = |key: &str| task[key].as_str().unwrap_or_default();
    let mut head = format!("{} {} — {}", field("icon"), field("id"), field("title"));
    if let Some(owner) = task["owner"].as_str() {
        head.push_str(&format!(" [{owner}"));
        if let Some(age) = task["age"].as_str() {
            head.push_str(&format!(" {age}"));
        }
        head.push(']');
    }
    if task.get("blocked_by").is_some() {
        head.push_str(&format!(
            " [waits: {}]",
            strings(&task["blocked_by"]).collect::<Vec<_>>().join(", ")
        ));
    }
    let mut rows = vec![head];
    if let Some(goal) = task["goal"].as_str() {
        rows.push(format!("  {goal}"));
    }
    if task.get("touches").is_some() {
        rows.push(format!(
            "  touches: {}",
            strings(&task["touches"]).collect::<Vec<_>>().join(", ")
        ));
    }
    rows
}

/// Clip after indentation so headers, tree rows and banners also fit narrow panels.
pub fn render_sidebar(payload: &Value, width: i32) -> String {
    let width = width.max(20) as usize;
    let mut lines = vec!["TideTable".to_owned(), "═".repeat(width.min(50))];
    let mut section = |title: &str, rows: Vec<String>, more: u64| {
        lines.push(clip(title, width));
        lines.push("─".repeat(width.min(50)));
        if rows.is_empty() {
            lines.push("  (none)".into());
        }
        lines.extend(rows.iter().map(|s| format!("  {}", clip(s, width - 2))));
        if more > 0 {
            lines.push(clip(&format!("  …{more} more"), width));
        }
    };
    let run = run_rows(&payload["run"]);
    if !run.is_empty() {
        section("Run", run, 0);
    }
    let phase = &payload["phase"];
    let label = format!(
        "Phase {}: {}",
        phase["id"].as_str().unwrap_or("?"),
        phase["title"].as_str().unwrap_or_default()
    );
    for (key, title) in [
        ("current", "Current"),
        ("concurrent", "Concurrent (safe to fan out)"),
        ("upcoming", "Upcoming"),
        ("phase", label.as_str()),
        ("overall", "Overall"),
    ] {
        let group = &payload[key];
        let rows = if let Some(tasks) = group["tasks"].as_array() {
            tasks.iter().flat_map(task_rows).collect()
        } else {
            strings(&group["tree"]).map(String::from).collect()
        };
        section(title, rows, group["more"].as_u64().unwrap_or_default());
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_uses_elapsed_whole_minutes_hours_and_days() {
        let now = "2026-09-23T12:30:00".parse().unwrap();
        for (stamp, expected) in [
            ("2026-09-23T12:31:00Z", "0m"),
            ("2026-09-23T11:30:01Z", "59m"),
            ("2026-09-23T11:30:00Z", "1h"),
            ("2026-09-22T12:30:01Z", "23h"),
            ("2026-09-22T12:30:00Z", "1d"),
        ] {
            assert_eq!(claim_age(stamp, now).as_deref(), Some(expected));
        }
        assert_eq!(claim_age("yesterday", now), None);
    }
}
