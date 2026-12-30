#![cfg(feature = "core")]

use std::{env, fs, process::Command};
use tidetable_tui::{Action, CoreRunner, LocalSource, Source};

#[test]
fn local_without_python() {
    // A child keeps PATH and agent configuration isolated from the test harness.
    let Some(root) = env::var_os("TT_TUI_TEST_CHILD") else {
        let root = env::temp_dir().join(format!("tt-tui-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let result = Command::new(env::current_exe().unwrap())
            .args(["--exact", "local_without_python", "--nocapture"])
            .current_dir(&root)
            .env("TT_TUI_TEST_CHILD", &root)
            .env("TIDETABLE_LEASE_MINUTES", "60")
            .env("PATH", &root)
            .env("TIDETABLE_CONFIG_HOME", root.join("config"))
            .env("TIDETABLE_EVENTS", "1")
            .env("TIDETABLE_SERVER", "http://127.0.0.1:1")
            .status()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(result.success());
        return;
    };

    let base = env::current_dir().unwrap();
    assert_eq!(
        base.canonicalize().unwrap(),
        fs::canonicalize(root).unwrap()
    );
    fs::create_dir("docs").unwrap();
    let file = "docs/todo.json";
    fs::write(
        file,
        r#"{"phases":[{"id":"1","title":"Ship","tasks":[
        {"id":"1.1","title":"Build","status":"pending","touches":["src/"],"goal":"Compile"},
        {"id":"1.2","title":"Fix","status":"pending","touches":["src/lib.rs"]},
        {"id":"1.3","title":"Test","status":"pending","prerequisites":["1.1"]}
    ]}]}"#,
    )
    .unwrap();
    let local =
        |owner: &str| LocalSource::new(CoreRunner, base.clone()).with_owner(Some(owner.into()));
    let mut user = local("alice");
    let first = user.snapshot().unwrap();
    assert_eq!(first.ready.len(), 2);
    assert_eq!(first.disjoint, ["1.1".to_string()].into());
    assert_eq!(first.blocked[0].id, "1.3");
    assert_eq!(first.details["1.1"].goal, "Compile");
    let id = String::from("1.1");
    let mut other = local("bob");
    other.snapshot().unwrap();
    // A new search would now choose a different file.
    fs::write("todo.json", "invalid").unwrap();
    user.act(&Action::Start { id: id.clone() }).unwrap();
    let running = user.snapshot().unwrap();
    assert_eq!(running.in_progress[0].owner.as_deref(), Some("alice"));
    assert!(running.disjoint.is_empty());
    let done = |task: &str| Action::Done {
        id: task.into(),
        changelog: Some(" shipped ".into()),
    };
    assert!(other.act(&done(&id)).unwrap_err().contains("alice"));
    let defer = Action::Defer {
        id: id.clone(),
        note: " check build ".into(),
    };
    user.act(&defer).unwrap();
    let review = user.snapshot().unwrap();
    assert_eq!(review.look_queue[0].note, "check build");
    assert!(review.deferred_at.contains_key(&id));
    assert!(review.blocked.is_empty());
    user.act(&Action::Reject { id: id.clone() }).unwrap();
    assert_eq!(user.snapshot().unwrap().blocked, first.blocked);
    user.act(&defer).unwrap();
    user.act(&Action::Clear { id }).unwrap();
    user.act(&done("1.2")).unwrap();
    user.act(&done("1.3")).unwrap();
    let finished = user.snapshot().unwrap();
    assert!(finished.phases[0].complete);
    assert!(finished.ready.is_empty());
    assert!(finished.look_queue.is_empty());
    assert_eq!(finished.changelog["1.2"], "shipped");
    assert!(local("bob")
        .snapshot()
        .unwrap_err()
        .to_string()
        .contains("Invalid JSON"));
}
