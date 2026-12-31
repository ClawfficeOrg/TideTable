//! Local command handlers for TKRun. The caller supplies an explicit todo path
//! after resolving defaults and deciding between local and hub mode.
pub(crate) mod add;
#[cfg(feature = "hub")]
pub(crate) mod hub;
mod transition;

use crate::{commands, events, schedule::default_owner, FileLock, Result, TextOutput, Todo};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::Value;
use std::path::Path;

/// Parse the verb followed by its arguments, with the todo path supplied to run().
#[derive(Debug, Parser)]
#[command(name = "tidetable")]
pub struct Mutation {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Args)]
struct Target {
    id: String,
    #[arg(long)]
    owner: Option<String>,
}

impl Target {
    fn new(id: &str, owner: Option<&str>) -> Self {
        Self {
            id: id.into(),
            owner: owner.map(String::from),
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Retirement {
    Cancelled,
    Moved,
}

#[derive(Debug, Subcommand)]
enum Action {
    Start {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        force: bool,
        #[arg(long, allow_negative_numbers = true)]
        lease: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    Done {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        changelog: Option<String>,
        #[arg(long)]
        json: bool,
    },
    LookDefer {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        note: Option<String>,
    },
    LookClear {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        reject: bool,
    },
    LookQueue {
        #[arg(long)]
        json: bool,
        #[arg(short, long)]
        verbose: bool,
    },
    Reset {
        #[command(flatten)]
        target: Target,
        // Only hub mode needs --force for reset.
        #[arg(long)]
        force: bool,
    },
    Status {
        #[command(flatten)]
        target: Target,
        status: Retirement,
        #[arg(long)]
        moved_to: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Add(add::NewTask),
    Move {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        phase: Option<String>,
        #[command(flatten)]
        placement: add::Placement,
    },
    AddPhase(add::NewPhase),
}

// Refusals and idempotent successes must leave both files untouched.
struct Outcome {
    output: TextOutput,
    event: Option<Value>,
    #[cfg(feature = "hub")]
    payload: Option<Value>,
}
impl Outcome {
    fn machine(mut lines: Vec<String>, event: Value, payload: Value) -> Self {
        lines.push(pretty(payload.clone()));
        let result = Self::changed(lines.join("\n"), event);
        #[cfg(feature = "hub")]
        let result = Self {
            payload: Some(payload),
            ..result
        };
        result
    }
    fn refuse(reason: impl std::fmt::Display) -> Self {
        Self {
            output: TextOutput::failure(format!("Error: {reason}")),
            event: None,
            #[cfg(feature = "hub")]
            payload: None,
        }
    }
    fn changed(text: String, event: Value) -> Self {
        Self {
            output: TextOutput::success(text),
            event: Some(event),
            #[cfg(feature = "hub")]
            payload: None,
        }
    }
}

fn pretty(value: Value) -> String {
    serde_json::to_string_pretty(&value).expect("JSON value")
}

impl Mutation {
    // Embedded callers pass data directly. In particular, a note beginning
    // with "--" must never become an option such as --force.
    pub fn start(id: &str, owner: Option<&str>) -> Self {
        Self {
            action: Action::Start {
                target: Target::new(id, owner),
                force: false,
                lease: None,
                json: false,
            },
        }
    }

    pub fn done(id: &str, owner: Option<&str>, changelog: Option<&str>) -> Self {
        Self {
            action: Action::Done {
                target: Target::new(id, owner),
                force: false,
                changelog: changelog.map(String::from),
                json: false,
            },
        }
    }

    pub fn look_defer(id: &str, owner: Option<&str>, note: Option<&str>) -> Self {
        Self {
            action: Action::LookDefer {
                target: Target::new(id, owner),
                force: false,
                note: note.map(String::from),
            },
        }
    }

    pub fn look_clear(id: &str, owner: Option<&str>, reject: bool) -> Self {
        Self {
            action: Action::LookClear {
                target: Target::new(id, owner),
                reject,
            },
        }
    }

    pub fn run(&self, path: impl AsRef<Path>) -> Result<TextOutput> {
        let path = path.as_ref();
        if let Action::LookQueue { json, verbose } = self.action {
            return Ok(queue(&Todo::load(path)?, path, json, verbose));
        }
        // Reject invalid arguments before waiting on an unrelated writer.
        match &self.action {
            Action::Status {
                status: Retirement::Moved,
                moved_to,
                ..
            } if moved_to.as_deref().is_none_or(str::is_empty) => {
                return Ok(TextOutput::failure(
                    "Error: --moved-to is required when setting status to moved".into(),
                ));
            }
            Action::AddPhase(args) => {
                if let Some(reason) = args.refusal() {
                    return Ok(Outcome::refuse(reason).output);
                }
            }
            _ => {}
        }
        let lock = FileLock::acquire(path)?;
        let mut todo = Todo::load(path)?;
        let Outcome {
            mut output, event, ..
        } = match &self.action {
            Action::Add(args) => args.apply(&mut todo, path)?,
            Action::Move {
                target,
                phase,
                placement,
            } => {
                let owner = target.owner.clone().unwrap_or_else(default_owner);
                match placement.reorder(&mut todo, &target.id, phase.as_deref()) {
                    Ok(result) => {
                        let mut message = format!(
                            "Moved task {} to position {}",
                            target.id,
                            result["index"].as_u64().unwrap() + 1
                        );
                        if let Some(warning) = result["warning"].as_str() {
                            message.push('\n');
                            message.push_str(warning);
                        }
                        let mut event = serde_json::json!({"event":"move","owner":owner});
                        event
                            .as_object_mut()
                            .unwrap()
                            .extend(result.as_object().unwrap().clone());
                        Outcome::changed(message, event)
                    }
                    Err(reason) => Outcome::refuse(reason),
                }
            }
            Action::AddPhase(args) => args.apply(&mut todo),
            Action::Start { target, .. }
            | Action::Done { target, .. }
            | Action::LookDefer { target, .. }
            | Action::LookClear { target, .. }
            | Action::Reset { target, .. }
            | Action::Status { target, .. } => {
                let owner = target
                    .owner
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(default_owner);
                transition::apply(&mut todo, path, &target.id, &owner, &self.action)
            }
            Action::LookQueue { .. } => unreachable!(),
        };
        if let Some(event) = event {
            todo.save(path)?;
            let fields = event
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, _)| *k != "event")
                .map(|(k, v)| (k.as_str(), v.clone()));
            let entry = events::event(event["event"].as_str().unwrap(), fields);
            events::append_event(path, &entry);
        }
        if let Some(reason) = lock.broke_stale_lock() {
            let name = lock.path().file_name().unwrap().to_string_lossy();
            output.text = format!("! Broke a stale lock on {name}: {reason}\n{}", output.text);
        }
        Ok(output)
    }
}

fn queue(todo: &Todo, path: &Path, machine: bool, verbose: bool) -> TextOutput {
    let payload = commands::look_queue(todo).json;
    if machine {
        return TextOutput::success(pretty(payload));
    }
    let mut lines = Vec::new();
    for row in payload["queue"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        let title = row["title"].as_str().unwrap();
        let note = row["note"].as_str().unwrap();
        let mut line = format!("  {id} - {title}");
        let pointer = note.chars().count() < 80 && note.to_lowercase().contains("success criteria");
        if !note.is_empty() && !(verbose && pointer) {
            line.push_str(&format!("\n      check: {note}"));
        }
        if verbose {
            for criterion in row["success"].as_array().unwrap() {
                line.push_str(&format!(
                    "\n      [ ] {}",
                    criterion.as_str().unwrap_or_default()
                ));
            }
            line.push('\n');
        }
        lines.push(line);
    }
    TextOutput::success(if lines.is_empty() {
        "Human look queue is empty.".into()
    } else {
        format!(
            "Needs a human look ({})\n{}\n{}\n\nClear one: tidetable look-clear {} <id>",
            lines.len(),
            "=".repeat(50),
            lines.join("\n"),
            path.display()
        )
    })
}
