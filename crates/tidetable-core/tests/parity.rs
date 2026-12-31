//! The read commands against the Python CLI: the same files, the same JSON, the same exit
//! code. Needs `TIDETABLE_PYTHON`, the interpreter to run; CI sets it.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{repo, TempDir};
use serde_json::{json, Map, Value};
use tidetable_core::agents::Tiers;
use tidetable_core::commands::{self, Output};
use tidetable_core::paths::paths_conflict;
use tidetable_core::Todo;

const ME: &str = "me";
const PAST: &str = "2020-01-01T00:00:00Z";
const FUTURE: &str = "2999-01-01T00:00:00Z";

/// Reads `[argv, ...]` and `[[path, path], ...]`; writes `[[exit code, output], ...]` and
/// whether each pair of paths conflicts.
const PYTHON: &str = r#"
import contextlib, io, json, sys
from tidetable import cli
def run(argv):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = cli.main(argv)
    return [code, json.loads(out.getvalue())]
runs, pairs = json.loads(sys.stdin.buffer.read())
json.dump([[run(a) for a in runs], [cli.paths_conflict(a, b) for a, b in pairs]], sys.stdout)
"#;

fn ask_python(python: &str, config_home: &Path, runs: &Value, pairs: &Value) -> Value {
    let mut child = Command::new(python)
        .args(["-c", PYTHON])
        .env("PYTHONPATH", repo())
        .env("PYTHONIOENCODING", "utf-8")
        .env("TIDETABLE_CONFIG_HOME", config_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!([runs, pairs]).to_string();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "the Python side failed");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The commands to compare on one file: the Python arguments and the Rust answer.
fn commands_on(path: &Path) -> Vec<(Vec<String>, Output)> {
    let todo = Todo::load(path).unwrap();
    let tiers = Tiers::resolve(&todo, path).unwrap();
    let mut out = Vec::new();
    let mut add = |command: &str, rest: &[&str], output| {
        let file = path.to_str().unwrap();
        let head = ["--local", command, file];
        let argv = head
            .iter()
            .chain(rest)
            .chain(&["--json"])
            .map(|s| s.to_string())
            .collect();
        out.push((argv, output));
    };
    add("ready", &[], commands::ready(&todo, &tiers, false));
    add(
        "ready",
        &["--disjoint"],
        commands::ready(&todo, &tiers, true),
    );
    for (resume, disjoint) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut flags = vec!["--owner", ME];
        flags.extend((!resume).then_some("--no-resume"));
        flags.extend(disjoint.then_some("--disjoint"));
        let output = commands::next(&todo, &tiers, ME, resume, disjoint);
        add("next", &flags, output);
    }
    add("list", &[], commands::list(&todo));
    for (width, height) in [(80, 40), (20, 10), (37, 28)] {
        let flags = [
            "--width",
            &width.to_string(),
            "--height",
            &height.to_string(),
        ];
        add(
            "sidebar",
            &flags,
            commands::sidebar(path, width, height).unwrap(),
        );
    }
    add("parallel", &[], commands::parallel(&todo, &tiers));
    let ids: Vec<_> = todo.tasks().filter_map(|(_, t)| t.id()).collect();
    for id in ids.iter().take(12).chain(&["9.9.9"]) {
        add("deps", &[id], commands::deps(&todo, id));
    }
    let history = |task, limit| commands::history(path, task, limit).unwrap();
    add("history", &[], history(None, 50));
    add("history", &["--limit", "2"], history(None, 2));
    add("history", &["--limit", "0"], history(None, 0));
    add("history", &["--task", "1.0.1"], history(Some("1.0.1"), 50));
    out
}

fn todo(phases: Value) -> Value {
    json!({"schema_version": "1.0.0", "phases": phases})
}

fn phase(id: &str, prerequisites: &[&str], tasks: &[Value]) -> Value {
    json!({"id": id, "title": format!("Phase {id}"), "prerequisites": prerequisites, "tasks": tasks})
}

fn task(id: &str, status: &str, more: Value) -> Value {
    let mut out = json!({"id": id, "title": format!("Task {id}"), "status": status});
    let fields = out.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    out
}

/// One file per state the scheduler tells apart.
fn states() -> Vec<(&'static str, Value)> {
    let held = |by: &str, until: &str| json!({"claimed_by": by, "claimed_at": PAST, "lease_expires_at": until});
    let one = |status: &str, more: Value| {
        todo(json!([phase("1.0", &[], &[task("1.0.1", status, more)])]))
    };
    vec![
        ("empty", todo(json!([]))),
        (
            "array priority",
            todo(json!([{"id":"1.0","task_order":"array","tasks":[
                task("1.0.3", "pending", json!({"touches":["src"]})),
                task("1.0.1", "pending", json!({"touches":["src/a"]})),
                task("1.0.2", "pending", json!({"prerequisites":["1.0.1"]}))
            ]}])),
        ),
        ("no phases key", json!({})),
        ("phase without tasks", todo(json!([{"id": "1.0"}]))),
        ("all done", one("done", json!({}))),
        (
            "one ready",
            one(
                "pending",
                json!({"goal": "g", "success": ["s"], "tests": "t"}),
            ),
        ),
        ("held by another", one("in_progress", held("other", FUTURE))),
        ("held by me", one("in_progress", held(ME, FUTURE))),
        ("lease expired", one("in_progress", held("other", PAST))),
        (
            "lease unreadable",
            one("in_progress", held("other", "soon")),
        ),
        (
            "claim without a lease",
            one("in_progress", json!({"claimed_by": "other"})),
        ),
        ("in progress, unclaimed", one("in_progress", json!({}))),
        (
            "claim left on a pending task",
            one("pending", held("other", FUTURE)),
        ),
        ("unknown status", one("paused", json!({}))),
        (
            "dates",
            todo(
                json!([{"id": "1.0", "title": "p", "planned_start": "2026-12-28", "due": "2027-01-01",
                "tasks": [task("1.0.1", "pending", json!({"planned_start": "2999-01-01",
                    "estimate_minutes": 90, "due": "2020-01-01", "started_at": PAST, "completed_at": PAST}))]}]),
            ),
        ),
        (
            "blocked by task and phase",
            todo(json!([
                phase(
                    "1.0",
                    &[],
                    &[
                        task("1.0.1", "needs_human_look", json!({})),
                        task("1.0.2", "pending", json!({"prerequisites": ["1.0.1"]})),
                        task(
                            "1.0.10",
                            "pending",
                            json!({"prerequisites": ["1.0.2", "1.0.3", "8.8.8"]})
                        ),
                        task("1.0.9", "pending", json!({})),
                        task("1.0.3", "cancelled", json!({})),
                    ]
                ),
                phase(
                    "2.0",
                    &["1.0", "7.0"],
                    &[task(
                        "2.0.1",
                        "pending",
                        json!({"prerequisites": ["1.0.2"]})
                    )]
                ),
                phase(
                    "0.9",
                    &[],
                    &[task("0.9.1", "moved", json!({"moved_to": "2.0.1"}))]
                ),
                phase("3.0", &["0.9"], &[task("3.0.1", "pending", json!({}))]),
            ])),
        ),
        (
            "ids that are not numbers, twice, and in a cycle",
            todo(json!([phase(
                "1.0",
                &[],
                &[
                    task("b.1", "pending", json!({})),
                    task("a", "pending", json!({})),
                    task("1.0.2", "pending", json!({"prerequisites": ["1.0.3"]})),
                    task("1.0.3", "pending", json!({"prerequisites": ["1.0.2"]})),
                    task("1.0.1", "done", json!({})),
                    task("1.0.1", "pending", json!({"title": "again"})),
                ]
            )])),
        ),
        ("tiers", {
            let mut data = todo(json!([phase(
                "1.0",
                &[],
                &[
                    task(
                        "1.0.1",
                        "pending",
                        json!({"complexity": "Low", "parallel_group": "g"})
                    ),
                    task(
                        "1.0.2",
                        "pending",
                        json!({"complexity": " very high ", "parallel_group": "h"})
                    ),
                    task(
                        "1.0.3",
                        "pending",
                        json!({"complexity": "High", "parallel_group": "g"})
                    ),
                    task(
                        "1.0.4",
                        "pending",
                        json!({"agent": "pro_dev_agent", "model": "mine"})
                    ),
                    task(
                        "1.0.5",
                        "pending",
                        json!({"agent": "nobody", "provider": "p", "parallel_group": ""})
                    ),
                    task(
                        "1.0.6",
                        "pending",
                        json!({"complexity": "Medium", "effort": "max"})
                    ),
                ]
            )]));
            data["agent_config"] = json!({"provider": "opencode-go", "tiers": {
                "flagship": {"complexity_range": "High to Very High", "duration_minutes": 5, "effort": "high"},
                "mid_dev_agent": {"model": null, "effort": "low"},
                "special": {"complexity_range": "low", "model": "tiny"},
                "broken": 3,
            }});
            data
        }),
    ]
}

/// Small numbers from a fixed seed, so a failure repeats.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) as usize % sides
    }
    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.roll(from.len())]
    }
    fn path(&mut self) -> String {
        const PARTS: [&str; 16] = [
            "src", "SRC", "docs", "a.rs", "b.rs", "*.rs", "a*", "*", "**", "?.rs", "..", ".", "",
            "[slug]", "Straße", "STRASSE",
        ];
        let parts: Vec<_> = (0..=self.roll(4)).map(|_| self.pick(&PARTS)).collect();
        parts.join(self.pick(&["/", "/", "/", "\\"]))
    }
    fn paths(&mut self) -> Vec<String> {
        (0..self.roll(3)).map(|_| self.path()).collect()
    }
    fn todo(&mut self) -> Value {
        const STATUSES: [&str; 9] = [
            "pending",
            "pending",
            "pending",
            "in_progress",
            "done",
            "done",
            "needs_human_look",
            "cancelled",
            "moved",
        ];
        let ids: Vec<_> = (0..12)
            .map(|i| format!("{}.0.{}", i / 4 + 1, i % 4 * 5 + 1))
            .collect();
        let phases = (1..=3).map(|p| {
            let tasks: Vec<_> = (0..4)
                .map(|t| {
                    let status = self.pick(&STATUSES);
                    let needs: Vec<_> = (0..self.roll(3)).map(|_| &ids[self.roll(12)]).collect();
                    let more = json!({
                        "prerequisites": needs,
                        "touches": self.paths(),
                        "parallel_group": self.pick(&["", "x", "y"]),
                        "complexity": self.pick(&["Low", "Medium", "High", "Very High", "?"]),
                        "claimed_by": self.pick(&["", ME, "other"]),
                        "lease_expires_at": self.pick(&[PAST, FUTURE]),
                    });
                    task(&ids[(p - 1) * 4 + 3 - t], status, more)
                })
                .collect();
            let before = format!("{}.0", self.roll(4) + 1);
            let needs = [before.as_str()];
            phase(&format!("{p}.0"), &needs[..self.roll(2)], &tasks)
        });
        todo(phases.collect())
    }
}

// The Python batch can run for a minute after Rust takes its snapshot.
// Stay halfway between day boundaries for valid claims. Keep the original
// timestamps in the actual checkout, and exercise age boundaries in sidebar.rs.
fn snapshot(dir: &TempDir, name: &str, mut data: Value) -> PathBuf {
    let held_since = (chrono::Utc::now() - chrono::TimeDelta::hours(60))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    if let Some(phases) = data.get_mut("phases").and_then(Value::as_array_mut) {
        for task in phases
            .iter_mut()
            .filter_map(|p| p.get_mut("tasks")?.as_array_mut())
            .flatten()
        {
            if task["claimed_at"]
                .as_str()
                .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
            {
                task["claimed_at"] = json!(held_since);
            }
        }
    }
    dir.file(name, data.to_string())
}

#[test]
fn the_read_commands_answer_as_the_python_cli_does() {
    let Ok(python) = std::env::var("TIDETABLE_PYTHON") else {
        eprintln!("skipped: TIDETABLE_PYTHON is not set");
        return;
    };
    // The only test in this process, so nothing else reads the environment meanwhile.
    let dir = TempDir::new();
    let home = dir.file(
        "agents.json",
        r#"{"tiers": {"basic_dev_agent": {"model": "user"}}}"#,
    );
    let home = home.parent().unwrap();
    std::env::set_var("TIDETABLE_CONFIG_HOME", home);

    let mut dice = Dice(20_261_223);
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let random = (0..150).map(|i| (format!("random {i}"), dice.todo()));
    let named = states()
        .into_iter()
        .map(|(name, data)| (name.to_string(), data));
    for (i, (name, data)) in named.chain(random.collect::<Vec<_>>()).enumerate() {
        let path = snapshot(&dir, &format!("todo-{i}.json"), data);
        if i % 2 == 0 {
            let events = "{\"task\": \"1.0.1\", \"n\": 1}\n{\"n\": 2}\nnot json\n[]\n{\"task\": \"1.0.1\", \"n\": 1e3}";
            dir.file(&format!("todo-{i}.json.events.jsonl"), events);
        }
        files.push((name, path));
    }
    for real in [
        "docs/todo.json",
        "examples/simple-project.json",
        "examples/zoidmatter-v7-example.json",
    ] {
        let source = repo().join(real);
        let data = tidetable_core::json::read_json(&source).unwrap();
        let path = snapshot(&dir, source.file_name().unwrap().to_str().unwrap(), data);
        let events = tidetable_core::events::events_path(&source);
        if events.is_file() {
            std::fs::copy(events, tidetable_core::events::events_path(&path)).unwrap();
        }
        files.push((real.into(), path));
    }
    // A repository with its own config, below the others so that only this file sees it.
    let nested = home.join("repo");
    std::fs::create_dir_all(nested.join(".tidetable")).unwrap();
    std::fs::create_dir_all(nested.join("docs")).unwrap();
    let config = json!({"provider": "opencode-go", "tiers": {"flagship": {"complexity_range": "Medium-High"}}});
    std::fs::write(nested.join(".tidetable/agents.json"), config.to_string()).unwrap();
    let in_repo = nested.join("docs/todo.json");
    // Without a config of its own, so the repository's has to win over the user's.
    let mut data = states().pop().unwrap().1;
    data.as_object_mut().unwrap().remove("agent_config");
    snapshot(&dir, "repo/docs/todo.json", data);
    files.push(("repo config".into(), in_repo));

    let ours: Vec<_> = files
        .iter()
        .flat_map(|(name, path)| commands_on(path).into_iter().map(move |run| (name, run)))
        .collect();
    let pairs: Vec<_> = (0..4000).map(|_| (dice.path(), dice.path())).collect();
    let runs = ours.iter().map(|(_, (argv, _))| argv.clone()).collect();
    let theirs = ask_python(&python, home, &runs, &json!(pairs));

    for ((name, (argv, output)), theirs) in ours.iter().zip(theirs[0].as_array().unwrap()) {
        let what = format!("{name}: {} {:?}", argv[1], &argv[3..]);
        assert_eq!(json!(output.exit_code), theirs[0], "exit code of {what}");
        assert_eq!(plain(&output.json), plain(&theirs[1]), "output of {what}");
    }
    for ((a, b), theirs) in pairs.iter().zip(theirs[1].as_array().unwrap()) {
        assert_eq!(json!(paths_conflict(a, b)), *theirs, "{a:?} ~ {b:?}");
    }
    let codes = |code| {
        ours.iter()
            .filter(|(_, (_, o))| o.exit_code == code)
            .count()
    };
    assert!(
        codes(0) > 1000 && codes(1) > 100,
        "the fixtures lost their variety"
    );
}

/// Numbers by value: Python rewrites `1e3` as `1000.0`.
fn plain(value: &Value) -> Value {
    match value {
        Value::Number(n) => format!("number {:?}", n.as_f64()).into(),
        Value::Array(items) => items.iter().map(plain).collect(),
        Value::Object(map) => {
            let map: Map<_, _> = map.iter().map(|(k, v)| (k.clone(), plain(v))).collect();
            map.into()
        }
        other => other.clone(),
    }
}
