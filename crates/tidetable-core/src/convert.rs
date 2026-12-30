//! One-way Markdown export for people reviewing a roadmap.
use crate::{json::write_text, FileLock, Result, TextOutput, Todo};
use serde_json::{Map, Value};

use std::path::Path;

fn text<'a>(item: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    item.get(key)?.as_str().filter(|s| !s.is_empty())
}

fn schedule(item: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    if let Some(start) = text(item, "planned_start") {
        parts.push(format!("starts {start}"));
    }
    // Hand-edited roadmaps can contain an unvalidated string estimate.
    if let Some(n) = item
        .get("estimate_minutes")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
    {
        parts.push(match (n / 60, n % 60) {
            (0, m) => format!("{m}m"),
            (h, 0) => format!("{h}h"),
            (h, m) => format!("{h}h {m}m"),
        });
    }
    for (field, label) in [
        ("due", "due"),
        ("started_at", "started"),
        ("completed_at", "completed"),
    ] {
        if let Some(value) = text(item, field) {
            parts.push(format!("{label} {value}"));
        }
    }
    parts.join(" · ")
}

pub fn to_markdown(todo: &Todo) -> String {
    let project = todo.data().get("project").unwrap_or(&Value::Null);
    let version = &project["version"];
    let name = project["name"].as_str().unwrap_or("Project");
    let milestone = version["milestone"].as_str().unwrap_or("?");
    let release = version["release_version"].as_str().unwrap_or("?");
    let mut lines = vec![format!("# {name} — {milestone} ({release})"), String::new()];
    if let Some(description) = project["description"].as_str().filter(|s| !s.is_empty()) {
        lines.extend([description.into(), String::new()]);
    }
    for phase in todo.phases() {
        let id = phase.id().unwrap_or("?");
        let title = phase.title().unwrap_or_default();
        lines.push(format!("## Phase {id} — {title}"));
        if let Some(goal) = text(phase.data(), "goal") {
            lines.push(format!("\n{goal}"));
        }
        let requires = phase.prerequisites();
        if !requires.is_empty() {
            lines.push(format!("\nRequires phases: {}", requires.join(", ")));
        }
        let plan = schedule(phase.data());
        if !plan.is_empty() {
            lines.push(format!("\nSchedule: {plan}"));
        }
        if let Some(tag) = phase
            .data()
            .get("release")
            .and_then(Value::as_object)
            .and_then(|r| text(r, "version"))
        {
            lines.push(format!("\nShips as **{tag}**"));
        }
        lines.push(String::new());
        for task in phase.tasks() {
            let status = text(task.data(), "status").unwrap_or("pending");
            let check = if status == "done" { "x" } else { " " };
            let id = task.id().unwrap_or("?");
            let title = task.title().unwrap_or_default();
            lines.push(format!("- [{check}] **{id}** {title} ({status})"));
            if let Some(goal) = text(task.data(), "goal") {
                lines.push(format!("  - Goal: {goal}"));
            }
            for (key, value) in [
                ("Requires", task.prerequisites().join(", ")),
                ("Schedule", schedule(task.data())),
                ("Touches", task.touches().join(", ")),
            ] {
                if !value.is_empty() {
                    lines.push(format!("  - {key}: {value}"));
                }
            }
            if let Some(criteria) = task.data().get("success").and_then(Value::as_array) {
                for criterion in criteria.iter().filter_map(Value::as_str) {
                    lines.push(format!("  - Success: {criterion}"));
                }
            }
            if let Some(tests) = text(task.data(), "tests") {
                lines.push(format!("  - Tests: {tests}"));
            }
        }
        lines.push(String::new());
    }
    format!("{}\n", lines.join("\n").trim_end())
}

/// The CLI's optional -o/--output destination. Without one return Markdown for stdout.
pub fn convert(todo: &Todo, output: Option<&Path>) -> Result<TextOutput> {
    let markdown = to_markdown(todo);
    if let Some(path) = output {
        let _lock = FileLock::acquire(path)?;
        write_text(path, markdown.into_bytes())?;
        Ok(TextOutput::success(format!("✓ Wrote {}", path.display())))
    } else {
        Ok(TextOutput::success(markdown))
    }
}
