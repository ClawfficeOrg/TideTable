#![cfg(feature = "hub")]
use std::{env, fs, process::Command};
use tidetable_core::hub::projection::{project_once, Database};

#[test]
fn live_hubs_and_clients() {
    let Some(python) = env::var_os("TIDETABLE_PYTHON") else {
        return;
    };
    let status = Command::new(python)
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/hub.py"
        ))
        .arg(env!("CARGO_BIN_EXE_tidetable"))
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn projection_replays_once_and_keeps_healthy_projects() {
    let root = env::temp_dir().join(format!("tt-projection-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let file = root.join("todo.json");
    fs::write(&file,r#"{"phases":[{"id":"1","tasks":[{"id":"1.1","title":"Ship","status":"pending","touches":["lib"]}]}]}"#).unwrap();
    fs::write(
        root.join("todo.json.events.jsonl"),
        "{\"at\":\"2026-12-30T00:00:00Z\",\"task\":\"1.1\",\"event\":\"add\"}\n",
    )
    .unwrap();
    let reg = root.join("registry.json");
    fs::write(&reg,serde_json::json!({"projects":[{"slug":"broken","todo_path":root.join("missing")},{"slug":"ok","todo_path":file}]}).to_string()).unwrap();
    let check = |mut db: Database<'_>| {
        let mut run = |seq| match &mut db {
            Database::Sqlite(c) => project_once(&reg, Database::Sqlite(c), Some(seq)).unwrap(),
            Database::Postgres(c) => project_once(&reg, Database::Postgres(c), Some(seq)).unwrap(),
        };
        let first = run(1);
        assert_eq!(first["broken"]["ok"], false);
        assert_eq!(
            first["ok"],
            serde_json::json!({"tasks":1,"events":1}),
            "{first}"
        );
        assert_eq!(run(2)["ok"]["events"], 0);
    };
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    check(Database::Sqlite(&mut db));
    assert_eq!(
        db.query_row("SELECT updated_seq FROM tasks_snap", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    if let Ok(port) = env::var("TT_TEST_POSTGRES_PORT") {
        let mut pg = postgres::Config::new()
            .host("127.0.0.1")
            .port(port.parse().unwrap())
            .user("postgres")
            .password(env::var("TT_TEST_POSTGRES_PASSWORD").unwrap())
            .connect(postgres::NoTls)
            .unwrap();
        pg.batch_execute(
            "BEGIN; CREATE SCHEMA projection_test; SET LOCAL search_path=projection_test;",
        )
        .unwrap();
        check(Database::Postgres(&mut pg));
        pg.batch_execute("ROLLBACK").unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}
