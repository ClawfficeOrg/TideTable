//! Validation keeps schema failures separate from graph errors and nonblocking warnings.
use crate::{
    json::read_json, schedule::id_key, time::parse_ts, Error, Result, Status, TextOutput, Todo,
    SCHEMA,
};
use indexmap::IndexMap;
use jsonschema::{
    error::{TypeKind, ValidationErrorKind as Kind},
    Validator,
};
use serde_json::{Map, Value};
use std::{collections::HashSet, path::Path, sync::LazyLock};

static VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    jsonschema::validator_for(&serde_json::from_str(SCHEMA).expect("embedded schema JSON"))
        .expect("valid todo-v1 schema")
});

pub fn validate(path: impl AsRef<Path>, schema_only: bool) -> Result<TextOutput> {
    let path = path.as_ref();
    let data = match read_json(path) {
        Ok(data) => data,
        Err(Error::Json { source, .. }) => {
            return Ok(TextOutput::failure(format!("✗ Invalid JSON: {source}")))
        }
        Err(e) => return Err(e),
    };
    if let Some((message, location)) = schema_error(&data) {
        return Ok(TextOutput::failure(format!(
            "✗ Invalid: {message}\n  Path: [{location}]"
        )));
    }
    finish_validation(data, path, schema_only)
}
pub(crate) fn schema_error(data: &Value) -> Option<(String, String)> {
    // Python's best_match prefers shallow failures before errors deeper in a document.
    if let Some(e) = VALIDATOR
        .iter_errors(data)
        .min_by_key(|e| e.instance_path.as_str().matches('/').count())
    {
        let value = repr(&e.instance);
        let message = match &e.kind {
            Kind::Required { property } => format!("{} is a required property", repr(property)),
            Kind::Constant { expected_value } => format!("{} was expected", repr(expected_value)),
            Kind::Pattern { pattern } => format!("{value} does not match {}", quoted(pattern)),
            Kind::Enum { options } => format!("{value} is not one of {}", repr(options)),
            Kind::Minimum { limit } => format!("{value} is less than the minimum of {limit}"),
            Kind::Type {
                kind: TypeKind::Single(t),
            } => format!("{value} is not of type '{t}'"),
            _ => e.to_string(),
        };
        let location = e
            .instance_path
            .as_str()
            .split('/')
            .skip(1)
            .map(|p| {
                if p.parse::<usize>().is_ok() {
                    p.into()
                } else {
                    quoted(&p.replace("~1", "/").replace("~0", "~"))
                }
            })
            .collect::<Vec<String>>()
            .join(", ");
        return Some((message, location));
    }
    None
}
fn finish_validation(data: Value, path: &Path, schema_only: bool) -> Result<TextOutput> {
    let mut lines = vec![format!(
        "✓ Schema: {} matches todo-v1.schema.json",
        path.display()
    )];
    if !schema_only {
        let Value::Object(data) = data else {
            unreachable!("schema requires an object")
        };
        let findings = semantic_errors(&Todo::from(data));
        lines.extend(
            findings
                .warnings
                .into_iter()
                .map(|w| format!("! Warning: {w}")),
        );
        if !findings.errors.is_empty() {
            lines.extend(findings.errors.into_iter().map(|e| format!("✗ {e}")));
            return Ok(TextOutput::failure(lines.join("\n")));
        }
        lines.push("✓ Semantics: ids unique, prerequisites resolve, no cycles".into());
    }
    Ok(TextOutput::success(lines.join("\n")))
}

pub(crate) fn quoted(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let escaped = s
        .replace('\\', "\\\\")
        .replace(q, &format!("\\{q}"))
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("{q}{escaped}{q}")
}

pub(crate) fn repr(v: &Value) -> String {
    match v {
        Value::String(s) => quoted(s),
        Value::Array(a) => format!("[{}]", a.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", quoted(k), repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => n.to_string(),
    }
}

pub(crate) fn valid_tag(s: &str) -> bool {
    !s.starts_with('-')
        && s != "HEAD"
        && !s.ends_with('.')
        && !s.contains("..")
        && !s.contains("@{")
        && !s.chars().any(|c| c <= ' ' || "\x7f~^:?*[\\".contains(c))
        && s.split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock"))
}

#[derive(Default, Debug)]
pub struct Findings {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Findings {
    // The schema checks the spelling of timestamps. Here we check the calendar.
    fn dates(&mut self, name: &str, item: &Map<String, Value>) {
        for key in ["planned_start", "due", "started_at", "completed_at"] {
            if let Some(v) = item.get(key) {
                if v.as_str().and_then(parse_ts).is_none() {
                    self.errors.push(format!(
                        "{name} {key} {} is not a date or a zoned timestamp",
                        repr(v)
                    ));
                }
            }
        }
        if let Some(v) = item.get("estimate_minutes") {
            if !v.is_number()
                || v.to_string().contains(['.', 'e', 'E', '-'])
                || v.as_u64() == Some(0)
            {
                self.errors.push(format!(
                    "{name} estimate_minutes {v} is not a positive whole number"
                ));
            }
        }
        for (first, last, verb) in [
            ("planned_start", "due", "is due"),
            ("started_at", "completed_at", "was completed"),
        ] {
            let get = |k| item.get(k).and_then(Value::as_str);
            let (Some(a), Some(b)) = (get(first), get(last)) else {
                continue;
            };
            let (Some(x), Some(y)) = (parse_ts(a), parse_ts(b)) else {
                continue;
            };
            let reversed = if a.len() == 10 || b.len() == 10 {
                b[..10] < a[..10]
            } else {
                // datetime.fromisoformat keeps microseconds.
                (y.0, y.1 / 1000) < (x.0, x.1 / 1000)
            };
            if reversed {
                self.warnings
                    .push(format!("{name} {verb} {b}, before its {first} {a}"));
            }
        }
    }
}

/// Requires a schema-checked todo. Preserve encounter order and the last definition
/// of duplicate IDs, just as the Python dicts do.
pub(crate) fn semantic_errors(todo: &Todo) -> Findings {
    let mut out = Findings::default();
    let mut phases = IndexMap::new();
    let mut tasks = IndexMap::new();
    for phase in todo.phases() {
        let id = phase.id().unwrap();
        if phases.insert(id, phase).is_some() {
            out.errors.push(format!("duplicate phase id: {id}"));
        }
    }
    for (phase, task) in todo.tasks() {
        let id = task.id().unwrap();
        if tasks.insert(id, task).is_some() {
            out.errors.push(format!("duplicate task id: {id}"));
        }
        let prefix = id.rsplit_once('.').unwrap().0;
        let pid = phase.id().unwrap();
        if prefix != pid {
            out.errors.push(format!(
                "task {id} sits in phase {pid} but its id implies phase {prefix}"
            ));
        }
    }
    for phase in todo.phases() {
        let id = phase.id().unwrap();
        for dep in phase.prerequisites() {
            if !phases.contains_key(dep) {
                out.errors
                    .push(format!("phase {id} requires unknown phase {dep}"));
            } else if dep == id {
                out.errors.push(format!("phase {id} requires itself"));
            }
        }
        if let Some(tag) = phase
            .data()
            .get("release")
            .and_then(|r| r.get("version"))
            .and_then(Value::as_str)
        {
            if !tag.is_empty() && !valid_tag(tag) {
                out.warnings.push(format!("phase {id} release.version {} is not a valid git tag name, so `release` will refuse it",quoted(tag)));
            }
        }
    }
    for phase in todo.phases() {
        out.dates(&format!("phase {}", phase.id().unwrap()), phase.data());
    }
    for (id, t) in &tasks {
        out.dates(&format!("task {id}"), t.data());
    }
    for (&id, t) in &tasks {
        for dep in t.prerequisites() {
            let Some(other) = tasks.get(dep) else {
                out.errors
                    .push(format!("task {id} requires unknown task {dep}"));
                continue;
            };
            if dep == id {
                out.errors.push(format!("task {id} requires itself"));
            } else if let Some(s @ (Status::Cancelled | Status::Moved)) = other.status() {
                out.warnings.push(format!("task {id} requires {dep}, which is {} and can never be done — {id} is blocked forever",s.as_str()));
            }
        }
        if t.status() == Some(Status::Moved) {
            match t.data().get("moved_to").and_then(Value::as_str) {
                None | Some("") => out
                    .errors
                    .push(format!("task {id} is moved but has no moved_to")),
                Some(to) if !tasks.contains_key(to) => out
                    .errors
                    .push(format!("task {id} moved_to {to}, which does not exist")),
                _ => {}
            }
        }
    }
    let before = out.errors.len();
    let node = |(id, deps): (&str, Vec<&str>)| {
        (id.to_owned(), deps.into_iter().map(String::from).collect())
    };
    cycles(
        tasks
            .into_iter()
            .map(|(id, t)| node((id, t.prerequisites())))
            .collect(),
        "prerequisite cycle",
        &mut out.errors,
    );
    cycles(
        phases
            .into_iter()
            .map(|(id, p)| node((id, p.prerequisites())))
            .collect(),
        "phase prerequisite cycle",
        &mut out.errors,
    );
    if out.errors.len() == before {
        // A phase waits on its open tasks. Each open task also waits on the
        // phases its containing phase requires.
        let mut graph = Graph::new();
        for p in todo.phases() {
            let mut open = Vec::new();
            let deps: Vec<_> = p
                .prerequisites()
                .iter()
                .map(|id| format!("phase {id}"))
                .collect();
            for t in p.tasks().filter(|t| !t.status().unwrap().is_terminal()) {
                let (id, mut edges) = node((t.id().unwrap(), t.prerequisites()));
                edges.extend(deps.iter().cloned());
                open.push(id.clone());
                graph.insert(id, edges);
            }
            graph.insert(format!("phase {}", p.id().unwrap()), open);
        }
        cycles(graph, "prerequisite cycle through a phase", &mut out.errors);
    }
    out
}

type Graph = IndexMap<String, Vec<String>>;

/// Iterative depth-first search. Track positions on the current path so a long
/// chain neither recurses nor copies every prefix of the chain.
fn cycles(graph: Graph, label: &str, errors: &mut Vec<String>) {
    let mut roots: Vec<_> = (0..graph.len()).collect();
    roots.sort_by_cached_key(|&i| id_key(graph.get_index(i).unwrap().0));
    let mut positions = vec![None; graph.len()];
    let mut finished = vec![false; graph.len()];
    let mut seen = HashSet::new();
    let mut path: Vec<usize> = Vec::new();
    for root in roots {
        let mut stack = vec![(root, false)];
        while let Some((i, leaving)) = stack.pop() {
            if leaving {
                finished[i] = true;
                path.pop();
            } else if finished[i] {
                continue;
            } else if let Some(start) = positions[i] {
                let mut signature = path[start..].to_vec();
                signature.sort_unstable();
                if seen.insert(signature) {
                    let chain = path[start..]
                        .iter()
                        .chain([&i])
                        .map(|&j| graph.get_index(j).unwrap().0.as_str())
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    errors.push(format!("{label}: {chain}"));
                }
            } else {
                positions[i] = Some(path.len());
                path.push(i);
                stack.push((i, true));
                for dep in &graph[i] {
                    if let Some(j) = graph.get_index_of(dep) {
                        stack.push((j, false));
                    }
                }
            }
        }
    }
}
