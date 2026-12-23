//! The lock between processes. A child process is this test binary running `child` alone,
//! with the job in the environment.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

use common::{repo, TempDir};
use serde_json::{json, Value};
use tidetable_core::json::{read_json, write_json};
use tidetable_core::{Error, FileLock, LockOptions, Todo};

const JOB: &str = "TIDETABLE_CORE_TEST_JOB";
const TARGET: &str = "TIDETABLE_CORE_TEST_TARGET";
const ROUNDS: u64 = 60;

fn spawn(job: &str, target: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env(JOB, job)
        .env(TARGET, target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Wait until the child prints `ready`.
fn await_ready(child: &mut Child) {
    let out = BufReader::new(child.stdout.as_mut().unwrap());
    assert!(out.lines().any(|l| l.unwrap().ends_with("ready")));
}

fn say_ready_and_wait() {
    println!("\nready");
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read_line(&mut String::new());
}

#[test]
fn child() {
    let Ok(job) = std::env::var(JOB) else { return };
    let target = PathBuf::from(std::env::var_os(TARGET).unwrap());
    match job.as_str() {
        "count" => count(&target, false),
        "count-among-crashes" => count(&target, true),
        "hold" => {
            let _lock = FileLock::acquire(&target).unwrap();
            say_ready_and_wait();
        }
        "crash" => {
            let _lock = patient().acquire(&target).unwrap();
            std::process::exit(0); // no destructors
        }
        "open" => {
            let _file = open_unshared(&target);
            say_ready_and_wait();
        }
        other => panic!("{other}"),
    }
}

/// A turn is not guaranteed while others hammer the lock, hence the long timeout.
fn patient() -> LockOptions {
    LockOptions {
        timeout: Duration::from_secs(100),
        poll: Duration::from_millis(2),
        ..LockOptions::default()
    }
}

/// Add one to the file's counter, under the lock, many times.
fn count(target: &Path, crashes: bool) {
    for _ in 0..ROUNDS {
        let lock = patient().acquire(target).unwrap();
        assert!(crashes || lock.broke_stale_lock().is_none());
        let n = read_json(target).unwrap()["n"].as_u64().unwrap();
        write_json(&json!({"n": n + 1}), target).unwrap();
    }
}

/// Open as Python and most Windows programs do: others may not delete or replace it.
fn open_unshared(path: &Path) -> fs::File {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1 | 2); // read, write
    }
    options.open(path).unwrap()
}

fn lock_file(target: &Path) -> PathBuf {
    target.with_file_name("todo.json.lock")
}

fn quick() -> LockOptions {
    LockOptions {
        timeout: Duration::from_millis(100),
        ..LockOptions::default()
    }
}

/// Run the children together; every update must be in the file and nothing left beside it.
fn assert_no_update_lost(dir: &TempDir, target: &Path, children: Vec<Child>) {
    let want = ROUNDS * children.len() as u64;
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    drop(patient().acquire(target).unwrap()); // clears a lock that the last crash left
    assert_eq!(read_json(target).unwrap()["n"].as_u64(), Some(want));
    assert_eq!(dir.names(), ["todo.json"]);
}

#[test]
fn processes_racing_for_the_lock_take_turns() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{\"n\": 0}\n");
    let children = (0..4).map(|_| spawn("count", &target)).collect();
    assert_no_update_lost(&dir, &target, children);
}

/// Several waiters judge the same lock abandoned at once. A late one must not delete the lock
/// that replaced it, which would let two processes in and lose an update.
#[test]
fn holders_crashing_in_the_race_cost_no_update() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{\"n\": 0}\n");
    let children = (0..4)
        .map(|_| spawn("count-among-crashes", &target))
        .collect();
    crash_repeatedly(&target);
    assert_no_update_lost(&dir, &target, children);
}

fn crash_repeatedly(target: &Path) {
    for _ in 0..12 {
        assert!(spawn("crash", target).wait().unwrap().success());
    }
}

/// Python and Rust on one file, with crashes. Needs `TIDETABLE_PYTHON`, the interpreter to run; CI sets it.
#[test]
fn python_and_rust_share_the_lock() {
    let Ok(python) = std::env::var("TIDETABLE_PYTHON") else {
        eprintln!("skipped: TIDETABLE_PYTHON is not set");
        return;
    };
    const SCRIPT: &str = "
import sys
from tidetable.jsonio import FileLock, read_json, write_json
for _ in range(int(sys.argv[2])):
    with FileLock(sys.argv[1], timeout=100, poll=0.002):
        write_json({'n': read_json(sys.argv[1])['n'] + 1}, sys.argv[1])
";
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{\"n\": 0}\n");
    let run_python = || {
        Command::new(&python)
            .args(["-c", SCRIPT])
            .arg(&target)
            .arg(ROUNDS.to_string())
            .env("PYTHONPATH", repo())
            .stdin(Stdio::null()) // Python hangs at startup on a pipe someone else is reading
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = vec![
        run_python(),
        spawn("count-among-crashes", &target),
        run_python(),
        spawn("count-among-crashes", &target),
    ];
    crash_repeatedly(&target);
    assert_no_update_lost(&dir, &target, children);
}

#[test]
fn the_loser_times_out_and_names_the_holder() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}");
    let mut holder = spawn("hold", &target);
    await_ready(&mut holder);

    let info = read_json(lock_file(&target)).unwrap();
    assert_eq!(info["pid"].as_u64(), Some(holder.id().into()));
    let error = quick().acquire(&target).unwrap_err();
    assert!(matches!(error, Error::LockTimeout { .. }));
    assert_eq!(
        error.to_string(),
        format!(
            "could not acquire {} within 0.1s (held by pid {} on {} since {}); \
             delete it if no other agent is running",
            lock_file(&target).display(),
            holder.id(),
            info["host"].as_str().unwrap(),
            info["at"].as_str().unwrap()
        )
    );

    drop(holder.stdin.take()); // the holder finishes, and the lock is free again
    let lock = FileLock::acquire(&target).unwrap();
    assert_eq!(lock.broke_stale_lock(), None);
    holder.wait().unwrap();
}

#[test]
fn a_crashed_holders_lock_is_broken_and_the_reason_reported() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}");
    let mut crashed = spawn("crash", &target);
    crashed.wait().unwrap();
    assert!(lock_file(&target).exists());

    let lock = quick().acquire(&target).unwrap();
    let reason = format!("holder pid {} is gone", crashed.id());
    assert_eq!(lock.broke_stale_lock(), Some(reason.as_str()));
    drop(lock);
    assert_eq!(dir.names(), ["todo.json"]);
}

/// Plant a lock file and try to take the lock at once.
fn against(content: Value, stale_after: Duration) -> Result<Option<String>, Error> {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}");
    dir.file("todo.json.lock", content.to_string());
    LockOptions {
        stale_after,
        ..quick()
    }
    .acquire(&target)
    .map(|lock| lock.broke_stale_lock().map(str::to_string))
}

#[test]
fn only_a_dead_pid_on_this_host_or_age_breaks_a_lock() {
    const DEAD: i64 = 2_147_483_647;
    let me = std::process::id();
    let long = Duration::from_secs(300);
    let gone = Some(format!("holder pid {DEAD} is gone"));

    // Pre-0.5 locks: a bare pid, no host.
    assert_eq!(against(json!(DEAD), long).unwrap(), gone);
    assert_eq!(against(json!({"pid": DEAD}), long).unwrap(), gone);

    // Alive wins over any age.
    against(json!({"pid": me}), Duration::ZERO).unwrap_err();

    // Another machine's pid, or no readable holder, proves nothing: only age decides.
    for unknown in [
        json!({"pid": DEAD, "host": "some-other-machine"}),
        json!({}),
        json!("junk"),
    ] {
        against(unknown.clone(), long).unwrap_err();
        let reason = against(unknown, Duration::ZERO).unwrap().unwrap();
        assert_eq!(reason, "held for 0s with no reachable holder");
    }
}

#[test]
fn release_waits_for_a_reader_of_the_lock_file() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}");
    let lock = FileLock::acquire(&target).unwrap();
    let reader = open_unshared(lock.path());
    let closer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        drop(reader);
    });
    drop(lock);
    closer.join().unwrap();
    assert_eq!(dir.names(), ["todo.json"]);
}

#[test]
fn a_reader_that_never_lets_go_does_not_leave_our_name_on_the_lock() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}");
    let lock = FileLock::acquire(&target).unwrap();
    let path = lock.path().to_path_buf();
    let _reader = open_unshared(&path);
    drop(lock); // no panic
    if cfg!(windows) {
        assert_eq!(fs::read(&path).unwrap(), b"");
    } else {
        assert!(!path.exists());
    }
}

#[test]
#[cfg(unix)] // Windows refuses to delete a lock its holder has open.
fn a_holder_whose_lock_was_broken_leaves_the_successors() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}");
    let slow = FileLock::acquire(&target).unwrap();
    fs::remove_file(slow.path()).unwrap(); // broken after stale_after
    let successor = FileLock::acquire(&target).unwrap();
    drop(slow);
    assert!(successor.path().exists());
    drop(successor);
    assert_eq!(dir.names(), ["todo.json"]);
}

#[test]
#[cfg(windows)]
fn windows_refuses_to_delete_a_held_lock() {
    let dir = TempDir::new();
    let lock = FileLock::acquire(dir.file("todo.json", "{}")).unwrap();
    assert!(fs::remove_file(lock.path()).is_err());
}

#[test]
fn a_write_succeeds_while_another_process_has_the_file_open() {
    let dir = TempDir::new();
    let target = dir.file("todo.json", "{}\n");
    let mut reader = spawn("open", &target);
    await_ready(&mut reader);
    let stdin = reader.stdin.take();
    let closer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        drop(stdin);
    });

    let started = Instant::now();
    let mut todo = Todo::load(&target).unwrap();
    todo.data_mut().insert("a".into(), json!(1));
    todo.save(&target).unwrap();
    if cfg!(windows) {
        assert!(
            started.elapsed() > Duration::from_millis(200),
            "the open file did not block the rename, so this tested nothing"
        );
    }
    closer.join().unwrap();
    reader.wait().unwrap();
    assert_eq!(Todo::load(&target).unwrap(), todo);
    assert_eq!(dir.names(), ["todo.json"]);
}
