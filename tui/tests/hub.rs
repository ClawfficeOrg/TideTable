//! Exercise the production HTTP adapter against Cargo's Rust hub on loopback.
use std::{
    env, fs,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
use tidetable_tui::{
    hub::{list_projects, HubSource, UreqHttp},
    Action, Source,
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn live_rust_hub() {
    let Some(bin) = env::var_os("TIDETABLE_TEST_HUB_BIN") else {
        return;
    };
    let root = env::temp_dir().join(format!("tt-hub-tui-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("todo.json");
    fs::write(&path,r#"{"phases":[{"id":"1","title":"Release","tasks":[{"id":"1.1","status":"pending","title":"Ship"}]}]}"#).unwrap();
    fs::write(
        root.join("registry.json"),
        serde_json::json!({"projects":[{"name":"Demo","slug":"demo","todo_path":path}]})
            .to_string(),
    )
    .unwrap();
    let mut cmd = Command::new(bin);
    for (k, _) in env::vars_os() {
        if ["TIDETABLE_", "TASKERKEEPER_", "TK_"]
            .iter()
            .any(|p| k.to_string_lossy().to_uppercase().starts_with(p))
        {
            cmd.env_remove(k);
        }
    }
    let mut server = Server(
        cmd.current_dir(&root)
            .env("TK_API_TOKEN", "fixture")
            .env("TIDETABLE_CONFIG_HOME", &root)
            .args(["serve", "--registry", "registry.json", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let url = format!("http://{}", line.split_whitespace().last().unwrap());
    let http = UreqHttp::new(&url, Some("fixture".into())).unwrap();
    assert_eq!(list_projects(&http).unwrap().len(), 1);
    let mut stream = BufReader::new(http.open_stream("demo").unwrap());
    let mut src = HubSource::new(http, "demo").with_owner(Some("tui-user".into()));
    let id = src.snapshot().unwrap().ready[0].id.clone();
    src.act(&Action::Start { id: id.clone() }).unwrap();
    assert_eq!(
        src.snapshot().unwrap().in_progress[0].owner.as_deref(),
        Some("tui-user")
    );
    let mut frame = String::new();
    stream.read_line(&mut frame).unwrap();
    assert!(frame.starts_with("id: demo:"));
    frame.clear();
    stream.read_line(&mut frame).unwrap();
    assert!(frame.starts_with("data:"));
    let defer = Action::Defer {
        id: id.clone(),
        note: "review".into(),
    };
    src.act(&defer).unwrap();
    assert_eq!(src.snapshot().unwrap().look_queue[0].note, "review");
    src.act(&Action::Reject { id: id.clone() }).unwrap();
    src.act(&defer).unwrap();
    src.act(&Action::Clear { id: id.clone() }).unwrap();
    assert!(src.snapshot().unwrap().phases[0].complete);
    src.act(&Action::Done {
        id,
        changelog: None,
    })
    .unwrap();
    drop(server);
    fs::remove_dir_all(root).unwrap();
}
