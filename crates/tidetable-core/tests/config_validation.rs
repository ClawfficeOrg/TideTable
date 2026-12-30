mod common;

use clap::Parser;
use common::{repo, TempDir};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};
use tidetable_core::{agents::Agents, validation::validate, TextOutput};

fn roadmap() -> Value {
    json!({"schema_version":"1.0.0","project":{"name":"A","version":{"milestone":"v1","release_version":"0.1.0"},"description":"test"},
    "phases":[{"id":"1.0","title":"one","goal":"start","tasks":[
        {"id":"1.0.1","title":"A","status":"pending","model":"local"},
        {"id":"1.0.2","title":"B","status":"pending","prerequisites":["1.0.1"]}]},
        {"id":"1.1","title":"two","goal":"finish","prerequisites":["1.0"],"tasks":[
        {"id":"1.1.1","title":"C","status":"pending"}]}]})
}

fn compare(home: &Path, runs: Vec<(Vec<String>, TextOutput)>) {
    let Ok(python) = std::env::var("TIDETABLE_PYTHON") else {
        return;
    };
    let cases = home.join("cases.json");
    fs::write(
        &cases,
        json!(runs.iter().map(|(args, _)| args).collect::<Vec<_>>()).to_string(),
    )
    .unwrap();
    let result = Command::new(python)
        .args([
            "-c",
            r#"
import contextlib,io,json,sys
from tidetable import cli
results=[]
for args in json.load(open(sys.argv[1], encoding='utf8')):
    out=io.StringIO()
    with contextlib.redirect_stdout(out):
        code=cli.main(['--local',*args])
    results.append([code,out.getvalue().rstrip('\n')])
json.dump(results,sys.stdout)
"#,
        ])
        .arg(cases)
        .env("PYTHONPATH", repo())
        .env("TIDETABLE_CONFIG_HOME", home)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let expected: Vec<(u8, String)> = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(expected.len(), runs.len());
    for ((args, got), (code, text)) in runs.into_iter().zip(expected) {
        assert_eq!(got.exit_code, code, "{args:?}: {}", got.text);
        if args.iter().any(|a| a == "--json") {
            let parse = |s: &str| serde_json::from_str::<Value>(s).unwrap();
            assert_eq!(parse(&got.text), parse(&text), "{args:?}");
        } else {
            assert_eq!(got.text, text, "{args:?}");
        }
    }
}

#[test]
fn validation_matches_python() {
    let dir = TempDir::new();
    let home = dir
        .file("todo.json", roadmap().to_string())
        .parent()
        .unwrap()
        .to_owned();
    let mut runs = Vec::new();
    for i in 0..19 {
        let mut data = roadmap();
        let p = &mut data["phases"];
        let a = &mut p[0]["tasks"][0];
        match i {
            0 => {}
            1 => a["prerequisites"] = json!(["1.0.2"]),
            2 => a["id"] = json!("1.0.2"),
            3 => a["prerequisites"] = json!(["9.9.9"]),
            4 => a["prerequisites"] = json!(["1.1.1"]),
            5 => p[0]["prerequisites"] = json!(["1.1"]),
            6 => {
                a["status"] = json!("cancelled");
                a["planned_start"] = json!("2026-10-01");
                a["due"] = json!("2026-09-01");
            }
            7 => {
                a["status"] = json!("moved");
                a["due"] = json!("2026-02-29");
            }
            8 => {
                a["status"] = json!("moved");
                a["moved_to"] = json!("9.0.9");
            }
            9 => {
                p[1]["id"] = json!("1.0");
                p[0]["prerequisites"] = json!(["9.0"]);
            }
            10 => a["status"] = json!("wrong"),
            11 => a["id"] = json!("oops"),
            12 => {
                a.as_object_mut().unwrap().remove("title");
            }
            13 => a["estimate_minutes"] = json!(0),
            14 => {
                p[0]["release"] = json!({"version":"bad tag"});
                p[0]["started_at"] = json!("2026-02-01T10:00Z");
                p[0]["completed_at"] = json!("2026-02-01T11:00+02:00");
            }
            15 => {
                a["status"] = json!("moved");
                a["moved_to"] = json!("1.1.1");
            }
            16 => a["prerequisites"] = json!(["1.0.1"]),
            17 => a["title"] = json!(123),
            _ => data["schema_version"] = json!("unknown"),
        }
        let file = dir.file(&format!("case{i}.json"), data.to_string());
        let result = validate(&file, false).unwrap();
        assert_eq!(
            result.exit_code,
            u8::from(!matches!(i, 0 | 6 | 14 | 15)),
            "{i}: {}",
            result.text
        );
        let mut args = vec!["validate".into(), file.display().to_string()];
        runs.push((args.clone(), result));
        if i == 1 {
            args.push("--schema-only".into());
            runs.push((args, validate(&file, true).unwrap()));
        }
    }
    compare(&home, runs);
}

#[test]
fn agent_commands_match_python() {
    let dir = TempDir::new();
    let file = dir.file("todo.json", roadmap().to_string());
    let root = file.parent().unwrap();
    let home = root.join("user");
    // An ancestor of the temp directory might itself be a configured repo.
    fs::create_dir(root.join(".tidetable")).unwrap();
    let initial = r#"{"version":1,"tiers":{},"keep":true}"#;
    let config = dir.file(".tidetable/agents.json", initial);
    std::env::set_var("TIDETABLE_CONFIG_HOME", &home);
    let mut runs = Vec::new();
    for line in [
        "show --json",
        "providers --json",
        "providers",
        "path",
        "path --scope repo",
        "path --scope todo",
        "use opencode-go",
        "set mid_dev_agent --model mine --option extra=a=b --option effort=high",
        "use anthropic --scope repo",
        "set basic_dev_agent --provider custom --scope repo",
        "use opencode-go --scope todo",
        "set mid_dev_agent --scope todo --model local",
        "show --json",
        "show",
        "providers --json",
        "unset mid_dev_agent --key extra --key effort",
        "unset mid_dev_agent --scope todo",
        "use --clear --scope todo",
        "use --clear --scope todo",
        "unset missing",
        "use unknown",
        "set flagship --option bad",
        "set flagship",
        "show --json",
    ] {
        let mut args = vec!["agents".to_owned()];
        args.extend(line.split_whitespace().map(str::to_owned));
        args.extend(["--todo".into(), file.display().to_string()]);
        let result = Agents::try_parse_from(&args).unwrap().run().unwrap();
        if line == "show --json" {
            assert!(result.text.contains("_sources"));
        }
        // With --clear, Python still accepts a positional provider and ignores it.
        if !line.contains("--clear") {
            let mut positional = args.clone();
            positional.remove(args.len() - 2);
            assert!(Agents::try_parse_from(positional).is_err(), "{line}");
        }
        runs.push((args, result));
    }
    assert_eq!(
        Agents::try_parse_from(["agents", "path", "--scope", "todo"])
            .unwrap()
            .run()
            .unwrap()
            .exit_code,
        1
    );
    if std::env::var_os("TIDETABLE_PYTHON").is_some() {
        let paths = [
            home.join("agents.json"),
            root.join(".tidetable/agents.json"),
            file.clone(),
        ];
        let snapshot = || {
            paths
                .each_ref()
                .map(|p| tidetable_core::json::read_json(p).unwrap())
        };
        let rust = snapshot();
        fs::remove_file(&paths[0]).unwrap();
        fs::write(config, initial).unwrap();
        fs::write(&file, roadmap().to_string()).unwrap();
        compare(&home, runs);
        assert_eq!(snapshot(), rust);
    }
}
