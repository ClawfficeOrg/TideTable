mod common;

use std::fs;

use common::{repo, TempDir};
use serde_json::json;
use tidetable_core::events::{append_event, event, events_path, read_events};
use tidetable_core::json::write_json;
use tidetable_core::{Error, Status, Todo, SCHEMA};

fn assert_round_trips(bytes: &[u8]) {
    let dir = TempDir::new();
    let path = dir.file("todo.json", bytes);
    Todo::load(&path).unwrap().save(&path).unwrap();
    let saved = fs::read(&path).unwrap();
    assert!(
        saved == bytes,
        "changed:\n{}",
        String::from_utf8_lossy(&saved)
    );
    assert_eq!(dir.names(), ["todo.json"], "a temp file was left behind");
}

#[test]
fn this_repos_roadmap_round_trips_byte_for_byte() {
    let text = fs::read_to_string(repo().join("docs/todo.json")).unwrap();
    let lf = text.replace("\r\n", "\n");
    assert_round_trips(lf.as_bytes());
    assert_round_trips(lf.replace('\n', "\r\n").as_bytes());
}

#[test]
fn unknown_keys_key_order_and_odd_values_survive() {
    // The text json.dump(indent=2, ensure_ascii=False) writes for these values.
    assert_round_trips(
        br#"{
  "zeta": 1,
  "alpha": {
    "tiny": 1e-07,
    "huge": 1e+16,
    "one": 1.0,
    "big": 123456789012345678901234567890,
    "empty": [],
    "none": {},
    "null": null
  },
  "text": "\u001f \b\f\n\r\t \" \\ / "#
            .iter()
            .chain("\u{7f} \u{2028} é ◐ 🌊\"\n}\n".as_bytes())
            .copied()
            .collect::<Vec<u8>>()
            .as_slice(),
    );
}

#[test]
fn a_new_file_gets_the_platforms_line_endings() {
    let dir = TempDir::new();
    let path = dir.file("x", "").with_file_name("new.json");
    write_json(&json!({"a": 1}), &path).unwrap();
    let want = if cfg!(windows) {
        "{\r\n  \"a\": 1\r\n}\r\n"
    } else {
        "{\n  \"a\": 1\n}\n"
    };
    assert_eq!(fs::read_to_string(&path).unwrap(), want);
}

#[test]
fn a_failed_write_leaves_the_target_and_no_temp_file() {
    let dir = TempDir::new();
    let blocked = dir.file("x", "").with_file_name("todo.json");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("in-the-way"), "").unwrap();
    assert!(matches!(
        write_json(&json!({}), &blocked),
        Err(Error::Io { .. })
    ));
    assert_eq!(dir.names(), ["todo.json", "x"]);
}

#[test]
fn bad_files_are_errors_that_name_the_file() {
    let dir = TempDir::new();
    let bad = dir.file("bad.json", "{\"phases\": [");
    assert!(matches!(Todo::load(&bad), Err(Error::Json { .. })));
    let list = dir.file("list.json", "[]");
    assert!(matches!(Todo::load(&list), Err(Error::NotAnObject { .. })));
    let missing = Todo::load(bad.with_file_name("missing.json")).unwrap_err();
    assert!(missing.to_string().contains("missing.json"), "{missing}");
}

#[test]
fn views_read_phases_and_tasks() {
    let data = json!({"phases": [
        {"id": "1.0", "title": "One", "goal": "g", "tasks": [
            {"id": "1.0.1", "title": "a", "status": "needs_human_look", "touches": ["src/"]},
            {"id": "1.0.2", "status": "bogus", "prerequisites": ["1.0.1"], "claimed_by": "me"},
        ]},
        {"id": "2.0", "prerequisites": ["1.0"]},
    ]});
    let todo = Todo::from(data.as_object().unwrap().clone());
    let tasks: Vec<_> = todo.tasks().collect();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].0.id(), Some("1.0"));
    assert_eq!(tasks[0].1.status(), Some(Status::NeedsHumanLook));
    assert_eq!(tasks[0].1.touches(), ["src/"]);
    assert_eq!(tasks[1].1.status(), None);
    assert_eq!(tasks[1].1.prerequisites(), ["1.0.1"]);
    assert_eq!(tasks[1].1.claimed_by(), Some("me"));
    let second = todo.phases().nth(1).unwrap();
    assert_eq!(second.prerequisites(), ["1.0"]);
    assert_eq!(second.tasks().count(), 0);
}

#[test]
fn the_statuses_are_the_schemas() {
    let schema: serde_json::Value = serde_json::from_str(SCHEMA).unwrap();
    let allowed = &schema["$defs"]["task"]["properties"]["status"]["enum"];
    assert_eq!(*allowed, json!(Status::ALL.map(Status::as_str)));
}

#[test]
fn events_append_in_pythons_form_and_survive_a_torn_line() {
    let dir = TempDir::new();
    let todo = dir.file("todo.json", "{}");
    let fields = [
        ("task", json!("1.0.1")),
        ("owner", json!(null)),
        ("paths", json!(["é", 2])),
    ];
    append_event(&todo, &event("start", fields));
    let log = events_path(&todo);
    let line = fs::read_to_string(&log).unwrap();
    let at = &line[8..28];
    assert_eq!(
        line,
        format!(
            "{{\"at\": \"{at}\", \"event\": \"start\", \"task\": \"1.0.1\", \"paths\": [\"é\", 2]}}\n"
        )
    );

    // Torn inside a two-byte character, as a crash would leave it.
    let torn = [line.as_bytes(), b"{\"event\": \"\xc3"].concat();
    fs::write(&log, &torn).unwrap();
    append_event(&todo, &event("done", []));
    assert!(
        fs::read(&log).unwrap().starts_with(&torn),
        "the log was rewritten"
    );
    let names: Vec<_> = read_events(&todo)
        .unwrap()
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["start", "done"]);
}

#[test]
fn no_log_reads_as_no_events() {
    let dir = TempDir::new();
    assert!(read_events(dir.file("todo.json", "{}")).unwrap().is_empty());
}
