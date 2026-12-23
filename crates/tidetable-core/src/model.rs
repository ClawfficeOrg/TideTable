//! The todo file, its phases and its tasks.
//!
//! [`Todo`] keeps the JSON it was loaded from and [`Phase`] and [`Task`] are views into it,
//! so a save keeps the key order and every key this version does not know. Views do not
//! validate: a missing or mistyped field reads as absent, and an entry that is not an
//! object is skipped.

use std::path::Path;

use serde_json::{Map, Value};

use crate::json::{read_json, write_json};
use crate::{Error, Result};

/// A task's status, in the order `list --json` counts them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Pending,
    InProgress,
    Done,
    NeedsHumanLook,
    Cancelled,
    Moved,
}

impl Status {
    pub const ALL: [Status; 6] = [
        Status::Pending,
        Status::InProgress,
        Status::Done,
        Status::NeedsHumanLook,
        Status::Cancelled,
        Status::Moved,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::InProgress => "in_progress",
            Status::Done => "done",
            Status::NeedsHumanLook => "needs_human_look",
            Status::Cancelled => "cancelled",
            Status::Moved => "moved",
        }
    }

    pub fn parse(text: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|s| s.as_str() == text)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Todo(Map<String, Value>);

impl Todo {
    pub fn load(path: impl AsRef<Path>) -> Result<Todo> {
        let path = path.as_ref();
        match read_json(path)? {
            Value::Object(data) => Ok(Todo(data)),
            _ => Err(Error::NotAnObject {
                path: path.to_path_buf(),
            }),
        }
    }

    /// Save atomically. Hold the [`FileLock`](crate::FileLock) from before the load.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        write_json(&self.0, path)
    }

    pub fn data(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn data_mut(&mut self) -> &mut Map<String, Value> {
        &mut self.0
    }

    /// The phases, in file order.
    pub fn phases(&self) -> impl Iterator<Item = Phase<'_>> {
        objects(&self.0, "phases").map(Phase)
    }

    /// Every task with its phase, in file order.
    pub fn tasks(&self) -> impl Iterator<Item = (Phase<'_>, Task<'_>)> {
        self.phases().flat_map(|p| p.tasks().map(move |t| (p, t)))
    }
}

impl From<Map<String, Value>> for Todo {
    fn from(data: Map<String, Value>) -> Todo {
        Todo(data)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Phase<'a>(&'a Map<String, Value>);

impl<'a> Phase<'a> {
    pub fn data(self) -> &'a Map<String, Value> {
        self.0
    }
    pub fn id(self) -> Option<&'a str> {
        text(self.0, "id")
    }
    pub fn title(self) -> Option<&'a str> {
        text(self.0, "title")
    }
    pub fn goal(self) -> Option<&'a str> {
        text(self.0, "goal")
    }
    /// Ids of the phases that must be complete first.
    pub fn prerequisites(self) -> Vec<&'a str> {
        texts(self.0, "prerequisites")
    }
    pub fn tasks(self) -> impl Iterator<Item = Task<'a>> {
        objects(self.0, "tasks").map(Task)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Task<'a>(&'a Map<String, Value>);

impl<'a> Task<'a> {
    /// The raw object, for the fields without an accessor.
    pub fn data(self) -> &'a Map<String, Value> {
        self.0
    }
    pub fn id(self) -> Option<&'a str> {
        text(self.0, "id")
    }
    pub fn title(self) -> Option<&'a str> {
        text(self.0, "title")
    }
    /// None when the status is missing or not one the schema allows.
    pub fn status(self) -> Option<Status> {
        text(self.0, "status").and_then(Status::parse)
    }
    pub fn goal(self) -> Option<&'a str> {
        text(self.0, "goal")
    }
    /// Ids of the tasks that must be done first.
    pub fn prerequisites(self) -> Vec<&'a str> {
        texts(self.0, "prerequisites")
    }
    /// Paths this task writes, as given.
    pub fn touches(self) -> Vec<&'a str> {
        texts(self.0, "touches")
    }
    pub fn claimed_by(self) -> Option<&'a str> {
        text(self.0, "claimed_by")
    }
    pub fn lease_expires_at(self) -> Option<&'a str> {
        text(self.0, "lease_expires_at")
    }
}

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)?.as_str()
}

fn items<'a>(map: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    map.get(key).and_then(Value::as_array).map_or(&[], |v| v)
}

fn texts<'a>(map: &'a Map<String, Value>, key: &str) -> Vec<&'a str> {
    items(map, key).iter().filter_map(Value::as_str).collect()
}

fn objects<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = &'a Map<String, Value>> {
    items(map, key).iter().filter_map(Value::as_object)
}
