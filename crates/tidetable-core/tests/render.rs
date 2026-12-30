//! Harness JSON is a wire format. Terminal and Markdown checks deliberately
//! allow differences in spacing, wrapping and decoration.
mod common;

use common::{repo, TempDir};
use serde_json::{json, Value};
use std::{fs, process::Command};
use tidetable_core::{
    commands,
    convert::{convert, to_markdown},
    runs::find_state,
    sidebar::{render_sidebar, sidebar_payload},
    Todo,
};

fn fixture() -> Value {
    json!({
        "project":{"name":"Harbor","version":{"milestone":"v3","release_version":"0.3.0"},"description":"Review me"},
        "phases":[
            {"id":"3.0","title":"Foundation with a deliberately long heading","goal":"Prepare",
             "planned_start":"2030-01-01","due":"2030-01-04","tasks":[
                {"id":"3.0.1","title":"Done","status":"done","estimate_minutes":60},
                {"id":"3.0.2","title":"船 — ⛵ navigating a long\nmultiline task","status":"in_progress",
                 "claimed_by":"worker","claimed_at":"2999-01-01T00:00:00Z","goal":"  First line  \nprivate details",
                 "touches":["C:\\private\\parser.rs","/private/src/"],"started_at":"2030-01-01T10:00:00Z"},
                {"id":"3.0.3","title":"Same file","status":"pending","touches":["C:/private/parser.rs"]},
                {"id":"3.0.4","title":"Other file","status":"pending","touches":["docs/guide.md"],
                 "prerequisites":["3.0.1"],"success":["One","Two"],"tests":"cargo test","estimate_minutes":90}
            ]},
            {"id":"3.1","title":"Ship","prerequisites":["3.0"],"release":{"version":"v0.3.0"},
             "tasks":[{"id":"3.1.1","title":"Later","status":"pending","goal":"Not on the blocked summary",
                  "prerequisites":["3.0.4"],"touches":["other/x"],"estimate_minutes":"90"}]},
            {"id":"3.2","title":"Review","tasks":[{"id":"3.2.1","title":"Look","status":"needs_human_look"}]},
            {"id":"3.3","title":"Archive","tasks":[]}
        ]
    })
}

fn model(v: Value) -> Todo {
    Todo::from(v.as_object().unwrap().clone())
}

#[test]
fn sections_are_ordered_and_budgeted() {
    let todo = model(fixture());
    let payload = sidebar_payload(&todo, 20, 10, None);
    let keys: Vec<_> = payload
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "current",
            "concurrent",
            "upcoming",
            "phase",
            "overall",
            "run"
        ]
    );
    let current = &payload["current"]["tasks"][0];
    assert_eq!(current["goal"], "First line");
    assert_eq!(current["age"], "0m");
    assert_eq!(current["touches"], json!(["parser.rs", "src"]));
    assert!(!payload.to_string().contains("private"));
    assert_eq!(payload["concurrent"]["deferred"], 1);
    assert_eq!(payload["concurrent"]["tasks"][0]["id"], "3.0.4");
    assert_eq!(payload["upcoming"]["tasks"][0]["id"], "3.0.3");
    let later = &payload["upcoming"]["tasks"][1];
    assert_eq!(later["id"], "3.1.1");
    assert!(later.get("goal").is_none() && later.get("touches").is_none());
    assert_eq!(payload["phase"]["more"], 1);
    assert_eq!(payload["overall"]["more"], 1);
    assert_eq!(
        payload["overall"]["tree"][2],
        "Phase 3.2: 0/1 done (complete)"
    );
    assert_eq!(sidebar_payload(&todo, -1, 0, None), payload);
    for width in [20, 21, 40, 80] {
        let text = render_sidebar(&sidebar_payload(&todo, width, 10, None), width);
        assert!(
            text.lines().all(|s| s.chars().count() <= width as usize),
            "{text}"
        );
        let mut lines = text.lines();
        for heading in ["Current", "Concurrent", "Upcoming", "Phase 3.0", "Overall"] {
            assert!(lines.any(|s| s.starts_with(heading)), "{text}");
        }
        assert!(text.contains("…1 more"));
        assert!(!text.contains("Run\n"));
    }
}

#[test]
fn task_sections_cap_independently_of_height() {
    let tasks: Vec<_> = (0..21)
        .map(|i| {
            json!({
                "id":format!("1.0.{i}"),"title":"Work",
                "status":if i<7{"in_progress"}else{"pending"},
                "touches":if i>=13{vec!["same"]}else{vec![]}
            })
        })
        .collect();
    let todo = model(json!({"phases":[{"id":"1.0","tasks":tasks}]}));
    let data = sidebar_payload(&todo, 80, 200, None);
    for (key, n, more) in [("current", 6, 1), ("concurrent", 4, 3), ("upcoming", 5, 2)] {
        assert_eq!(data[key]["tasks"].as_array().unwrap().len(), n);
        assert_eq!(data[key]["more"], more);
    }
    assert_eq!(data["concurrent"]["deferred"], 7);
}

#[test]
fn run_discovery_respects_legacy_dirs_sentinels_and_pid_reuse() {
    let dir = TempDir::new();
    let root = dir.file("root", "").parent().unwrap().to_path_buf();
    fs::create_dir(root.join("docs")).unwrap();
    let path = dir.file("docs/todo.json", fixture().to_string());
    fs::create_dir(root.join(".overnight")).unwrap();
    let log="## 2025-01-01 run (pid 5)\n- END (old)\n## 2026-10-14 run (pid 42)\n- worktree /x on tkrun/2026-10-14; deadline 03:05\n- START 3.0.2\n";
    dir.file(".overnight/log.md", log);
    let state = || find_state(path.parent().unwrap()).unwrap();
    assert_eq!(state()["status"], "stale");
    assert_eq!(state()["pid"], 42);
    assert_eq!(state()["dir"], ".overnight");
    dir.file(".overnight/STOP", "");
    assert_eq!(state()["status"], "stopped");
    dir.file(".overnight/KILL", "");
    assert_eq!(state()["status"], "killed");
    fs::create_dir(root.join(".tkrun")).unwrap();
    assert_eq!(state()["status"], "unknown");
    dir.file(".tkrun/log.md", format!("{log}- END (done)\n"));
    assert_eq!(state()["status"], "finished");
    dir.file(".tkrun/log.md", log);
    dir.file(".tkrun/pid", "0");
    assert!(state()["alive"].is_null());
    assert_eq!(state()["status"], "running");
    let pid = std::process::id();
    dir.file(".tkrun/pid", pid.to_string());
    if let Some(python) = std::env::var_os("TIDETABLE_PYTHON") {
        // A matching start token must not turn the live test process into a stale run.
        let token = Command::new(python)
            .args(["-c", "from tidetable.jsonio import _pid_start; import sys; print(_pid_start(int(sys.argv[1])) or '')"])
            .arg(pid.to_string())
            .env("PYTHONPATH", repo())
            .output().unwrap();
        assert!(token.status.success());
        let start = String::from_utf8(token.stdout).unwrap();
        dir.file(".tkrun/pid.start", format!("{pid} {}\n", start.trim()));
    }
    let payload = commands::sidebar(&path, 60, 40).unwrap().json;
    assert_eq!(payload["run"]["pid"], pid);
    assert_eq!(payload["run"]["status"], "running");
    let text = render_sidebar(&payload, 60);
    for label in ["Run\n", "tkrun/2026-10-14", "deadline 03:05", "START 3.0.2"] {
        assert!(text.contains(label), "{text}");
    }
    assert!(render_sidebar(&payload, 20)
        .lines()
        .all(|s| s.chars().count() <= 20));
    dir.file(".tkrun/pid.start", format!("{pid} earlier\n"));
    #[cfg(any(windows, target_os = "linux"))]
    assert_eq!(state()["status"], "stale");
}

fn structure(md: &str) -> Vec<String> {
    md.lines()
        .filter(|line| {
            line.starts_with('#')
                || line.starts_with("- [")
                || line.starts_with("  - ")
                || line.starts_with("Schedule:")
                || line.starts_with("Ships as")
                || line.starts_with("Requires phases:")
        })
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn markdown_preserves_phase_and_task_structure() {
    let dir = TempDir::new();
    let path = dir.file("todo.json", fixture().to_string());
    let todo = Todo::load(&path).unwrap();
    let md = to_markdown(&todo);
    assert!(md.starts_with("# Harbor — v3 (0.3.0)"));
    assert_eq!(md.matches("## Phase ").count(), 4);
    assert_eq!(md.matches("- [x]").count(), 1);
    assert_eq!(md.matches("- [ ]").count(), 5);
    assert!(md.contains("Schedule: 1h 30m"));
    assert!(md.contains("  - Success: One\n  - Success: Two"));
    assert!(md.contains("  - Touches: docs/guide.md"));
    assert!(md.contains("Ships as **v0.3.0**"));
    let output = path.with_extension("md");
    assert_eq!(convert(&todo, Some(&output)).unwrap().exit_code, 0);
    assert_eq!(
        structure(&fs::read_to_string(output).unwrap()),
        structure(&md)
    );
}

#[test]
fn local_sidebar_and_markdown_match_python() {
    let Some(python) = std::env::var_os("TIDETABLE_PYTHON") else {
        return;
    };
    let dir = TempDir::new();
    let path = dir.file("todo.json", fixture().to_string());
    fs::create_dir(path.parent().unwrap().join(".tkrun")).unwrap();
    dir.file(
        ".tkrun/log.md",
        "## 2026-10-14 run (pid 42)\n- worktree /x on branch/test; deadline 02:00\n- END (done)\n",
    );
    for file in [
        path,
        repo().join("examples/simple-project.json"),
        repo().join("examples/zoidmatter-v7-example.json"),
    ] {
        let cli = |verb: &str, flags: &[&str]| {
            let result = Command::new(&python)
                .args(["-m", "tidetable", "--local", verb])
                .arg(&file)
                .args(flags)
                .env("PYTHONPATH", repo())
                .env("PYTHONIOENCODING", "utf-8")
                .env(
                    "TIDETABLE_CONFIG_HOME",
                    file.parent().unwrap().join("isolated"),
                )
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap()
        };
        let expected = cli("convert", &[]);
        assert_eq!(
            structure(&to_markdown(&Todo::load(&file).unwrap())),
            structure(&expected)
        );
        let expected = cli("sidebar", &["--width", "20", "--height", "10", "--json"]);
        assert_eq!(
            commands::sidebar(&file, 20, 10).unwrap().json,
            serde_json::from_str::<Value>(&expected).unwrap()
        );
    }
}
