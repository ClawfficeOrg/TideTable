mod common;
use clap::Parser;
use common::{repo, TempDir};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command, sync::Barrier, thread};
use tidetable_core::{
    events::{events_path, read_events},
    json::read_json,
    mutations::Mutation,
    TextOutput,
};

fn run(path: &Path, line: &str) -> TextOutput {
    let args = std::iter::once("tidetable").chain(line.split_whitespace());
    Mutation::try_parse_from(args).unwrap().run(path).unwrap()
}

#[test]
fn two_owners_only_one_claim() {
    let dir = TempDir::new();
    let path = dir.file(
        "todo.json",
        r#"{"phases":[{"id":"1.0","tasks":[{"id":"1.0.1","status":"pending"}]}]}"#,
    );
    let barrier = Barrier::new(2);
    let claim = |owner: &str| {
        barrier.wait();
        run(&path, &format!("start 1.0.1 --owner {owner} --lease 15"))
    };
    let (a, b) = thread::scope(|s| {
        let a = s.spawn(|| claim("a"));
        let b = claim("b");
        (a.join().unwrap(), b)
    });
    assert_eq!(a.exit_code + b.exit_code, 1);
    assert!(a.text.contains("is held by b until") || b.text.contains("is held by a until"));
    let data = read_json(&path).unwrap();
    let task = &data["phases"][0]["tasks"][0];
    let time =
        |key: &str| chrono::DateTime::parse_from_rfc3339(task[key].as_str().unwrap()).unwrap();
    assert_eq!(
        (time("lease_expires_at") - time("claimed_at")).num_minutes(),
        15
    );
    let owner = task["claimed_by"].as_str().unwrap();
    let refreshed = run(&path, &format!("start 1.0.1 --owner {owner} --json"));
    assert_eq!(refreshed.exit_code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&refreshed.text).unwrap()["refreshed"],
        true
    );
    assert_eq!(
        read_json(&path).unwrap()["phases"][0]["tasks"][0]["started_at"],
        task["started_at"]
    );
}

#[test]
fn retirement_parser_rejects_other_transitions() {
    for status in ["pending", "done", "in_progress", "needs_human_look"] {
        let e = Mutation::try_parse_from(["tidetable", "status", "1.0.1", status]).unwrap_err();
        assert_eq!(e.exit_code(), 2);
    }
}

const STEPS: &[&str] = &[
    "look-queue --json",
    "look-queue",
    "start 9.9.9",
    "done 9.9.9",
    "look-clear 1.0.1",
    "start 1.0.2",
    "done 1.0.2",
    "look-defer 1.0.2",
    "start 1.1.1",
    "start 1.0.2 --force --json",
    "done 1.0.2 --force",
    "reset 1.0.2",
    "look-defer 1.0.2 --force",
    "look-clear 1.0.2 --reject",
    "start 1.0.1 --lease 45",
    "start 1.0.1 --json",
    "start 1.0.1",
    "start 1.0.1 --owner other --force",
    "done 1.0.1 --owner other",
    "look-defer 1.0.1 --owner other",
    "status 1.0.1 cancelled --owner other",
    "look-defer 1.0.1 --note inspect --owner other --force",
    "look-queue --json",
    "look-queue",
    "look-queue --verbose",
    "start 1.0.1",
    "start 1.0.2",
    "reset 1.0.2 --owner other",
    "look-clear 1.0.1",
    "done 1.0.1 --json",
    "look-defer 1.0.1",
    "start 1.0.1",
    "reset 1.0.1",
    "done 1.0.1 --changelog Alpha",
    "reset 1.0.1",
    "done 1.0.1 --json",
    "start 1.0.2",
    "status 1.0.2 cancelled --owner other --force",
    "start 1.0.2",
    "look-defer 1.0.2 --force",
    "reset 1.0.2",
    "status 1.0.2 moved",
    "status 1.0.2 moved --moved-to 9.0.1",
    "status 1.0.2 moved --moved-to 1.0.1",
    "start 1.0.2",
    "look-defer 1.0.2 --force",
    "reset 1.0.2",
    "start 1.0.2",
    "done 1.0.2 --owner other --force --json",
    "start 1.1.1 --json",
    "done 1.1.1 --changelog Beta --json",
    "reset 1.1.1",
    "done 1.1.1",
    "start 1.2.1",
    "reset 1.2.1",
    "add-phase --phase x --title X",
    "add-phase --phase 1.0 --title X",
    "add-phase --phase 2.0 --title X --after 1.1 --before 1.2",
    "add-phase --phase 2.0 --title X --prereq 2.0",
    "add-phase --phase 2.0 --title X --prereq 9.0",
    "add-phase --phase 2.0 --title X --after 9.0",
    "add-phase --phase 2.0 --title X --after 1.1 --prereq 1.0 --due 2035-03-02",
    "add-phase --phase 3.0 --title Y --before 1.2 --planned-start 2035-03-01T12:30+02:00",
    "add-phase --phase 4.0 --title Z",
    "add --phase 9.0 --title Bad",
    "add --phase 1.0 --title Bad --prereq 9.0.1",
    "add --phase 1.0 --title Default",
    "add --phase 2.0 --title Explicit --agent flagship",
    "add --phase 2.0 --title Scheduled --goal Ship --prereq 1.0.1 --prereq 1.0.2 --complexity High --touches x --touches y --success A --success B --parallel-group group --estimate 1h30m --planned-start 2035-01-01T12:30 --due 2035-01-03T10:15:00Z",
    "add --before 1.0.1 --title Earlier",
    "add --after 1.0.1 --title Later",
    "add --phase 1.0 --position first --title First",
    "add --phase 1.0 --position last --title Last",
    "add --next --title Next",
    "add --before 8.0.9 --title Invalid",
    "move 1.0.1 --next",
    "move 1.0.1 --after 1.0.2",
    "move 1.0.1 --before 1.0.1",
    "move 1.0.1 --phase 2.0 --position last",
    "move 1.0.1 --position first",
];

// Compare each transition, not just the final file. Only the wall clock changes
// between runs. Keep fixed fixture timestamps, field order and event bytes intact.
const PYTHON: &str = r#"
import contextlib,datetime,io,json,pathlib,re,sys
from tidetable import cli
path=pathlib.Path(sys.argv[1])
events=pathlib.Path(str(path)+'.events.jsonl')
cases=json.loads(pathlib.Path(sys.argv[2]).read_text(encoding='utf8'))
now=datetime.datetime.now(datetime.timezone.utc)
def normalize(s):
    def stamp(m):
        t=datetime.datetime.fromisoformat(m[0].replace('Z','+00:00'))
        return '<clock>' if abs((t-now).total_seconds())<86400 else m[0]
    return re.sub(r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ',stamp,s)
for args,code,text,data,log in cases:
    verb,*rest=args.split()
    out=io.StringIO()
    with contextlib.redirect_stdout(out):
        actual=cli.main(['--local',verb,str(path),*rest])
    assert actual==code,(args,actual,code,out.getvalue(),text)
    for label,a,b in [('stdout',out.getvalue().removesuffix('\n'),text),
                      ('todo',path.read_text(encoding='utf8'),data),
                      ('event',events.read_bytes().decode() if events.exists() else '',log)]:
        a,b=normalize(a),normalize(b)
        if a!=b:
            i=next((i for i,(x,y) in enumerate(zip(a,b)) if x!=y),min(len(a),len(b)))
            raise AssertionError((args,label,'python',a[max(0,i-40):i+130],'rust',b[max(0,i-40):i+130]))
"#;

#[test]
fn local_mutations_match_python() {
    let dir = TempDir::new();
    let initial=json!({"extra":"preserved","agent_config":{"tiers":{"basic_dev_agent":{"complexity_range":"High"}}},
        "phases":[{"id":"1.0","tasks":[
            {"id":"1.0.1","title":"First","status":"pending","success":["Check","Ship"]},
            {"id":"1.0.2","title":"Second","status":"pending","prerequisites":["1.0.1"]}]},
            {"id":"1.1","prerequisites":["1.0"],"release":{"version":"v1","tag_on_complete":true},
             "tasks":[{"id":"1.1.1","status":"in_progress","claimed_by":"old","claimed_at":"1999-01-01T00:00:00Z","lease_expires_at":"1999-01-01T01:00:00Z"}]},
            {"id":"1.2","tasks":[{"id":"1.2.1","status":"in_progress","claimed_by":"legacy"}]}]}).to_string();
    let path = dir.file("todo.json", &initial);
    let home = path.parent().unwrap();
    fs::create_dir(home.join(".tidetable")).unwrap();
    dir.file(".tidetable/agents.json", "{}");
    std::env::set_var("TIDETABLE_CONFIG_HOME", home);
    std::env::set_var("TIDETABLE_OWNER", "me");
    std::env::set_var("TIDETABLE_EVENTS", "1");
    std::env::set_var("TIDETABLE_LEASE_MINUTES", "60");
    let mut cases = Vec::new();
    for &line in STEPS {
        let out = run(&path, line);
        let data = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        let log = fs::read_to_string(events_path(&path)).unwrap_or_default();
        cases.push(json!([line, out.exit_code, out.text, data, log]));
    }
    let saved = read_json(&path).unwrap();
    assert_eq!(saved["phases"][2]["tasks"][1]["agent"], "basic_dev_agent");
    assert_eq!(saved["phases"][2]["tasks"][1]["estimate_minutes"], 90);
    assert!(read_events(&path).unwrap().len() > 20);
    if let Some(python) = std::env::var_os("TIDETABLE_PYTHON") {
        let cases = dir.file("cases.json", serde_json::to_vec(&cases).unwrap());
        fs::write(&path, initial).unwrap();
        fs::remove_file(events_path(&path)).unwrap();
        let result = Command::new(python)
            .args(["-c", PYTHON])
            .arg(&path)
            .arg(cases)
            .env("PYTHONPATH", repo())
            .env("PYTHONIOENCODING", "utf-8")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
