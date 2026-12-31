//! HTTP boundary. Blocking disk, SQLite and lock operations stay off Tokio workers.
mod admin;
mod auth;
pub mod projection;
pub mod remote;
pub(crate) mod sessions;
mod stream;
use crate::{
    agents::Tiers, commands, events, json::read_json, schedule::default_owner, validation, Error,
    Todo,
};
use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(clap::Args, Clone)]
pub struct Serve {
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,
    #[arg(long, default_value_t = 8471)]
    port: u16,
    #[arg(long, default_value = "deploy/registry.json")]
    registry: PathBuf,
    #[arg(long)]
    sessions_db: Option<PathBuf>,
    #[arg(long)]
    tokens_db: Option<PathBuf>,
}

pub(super) struct Hub {
    registry: PathBuf,
    sessions: PathBuf,
    tokens: PathBuf,
}
pub(crate) type Failure = (u16, Value);
pub(crate) type Api<T = Value> = Result<T, Failure>;
pub(crate) struct Worker {
    pub actor: String,
    pub owner: String,
    pub maintainer: bool,
}

pub(crate) fn error(code: u16, message: impl ToString) -> Failure {
    (code, json!({"error":message.to_string()}))
}
#[track_caller]
pub(crate) fn internal<E>(_: E) -> Failure {
    // Avoid logging request bodies, credential headers or database contents.
    eprintln!(
        "Hub error at {} ({})",
        std::panic::Location::caller(),
        std::any::type_name::<E>()
    );
    error(500, "internal error; see the hub's log")
}
pub(crate) fn disk(e: Error) -> Failure {
    match e {
        Error::Io { path, source } if source.kind() == std::io::ErrorKind::NotFound => {
            error(404, format!("not found: {}", path.display()))
        }
        Error::LockTimeout { .. } => error(
            503,
            "another process is writing this file; nothing was saved, try again",
        ),
        Error::Json { source, .. } => error(500, format!("invalid JSON: {source}")),
        _ => internal(e),
    }
}
pub(crate) fn string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
pub(crate) fn text(body: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .map(|k| string(&body[k]).trim().to_string())
        .find(|s| !s.is_empty())
}
pub(crate) fn yes(v: &Value) -> bool {
    matches!(
        string(v).trim().to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "1"
    )
}
pub(crate) fn off(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "false" | "no" | "off" | "0"
    )
}
impl Serve {
    pub fn run(self) -> std::io::Result<()> {
        let db = |explicit: Option<PathBuf>, key: &str, name: &str| {
            explicit
                .or_else(|| {
                    env::var(key)
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .map(PathBuf::from)
                })
                .unwrap_or_else(|| self.registry.with_file_name(name))
        };
        let hub = Hub {
            sessions: db(self.sessions_db, "TK_SESSIONS_DB", "sessions.db"),
            tokens: db(self.tokens_db, "TK_TOKENS_DB", "tokens.db"),
            registry: self.registry,
        };
        tokio::runtime::Runtime::new()?.block_on(async move {
            let listener = tokio::net::TcpListener::bind((self.bind.as_str(), self.port)).await?;
            println!("✓ Serving TideTable core API on {}", listener.local_addr()?);
            axum::serve(
                listener,
                Router::new().fallback(handler).with_state(Arc::new(hub)),
            )
            .await
        })
    }
}
pub(crate) const READS: &[&str] = &[
    "ready",
    "next",
    "deps",
    "history",
    "list",
    "parallel",
    "sidebar",
    "look-queue",
    "validate",
    "conflicts",
    "sessions",
    "base",
];
pub(crate) const WRITES: &[&str] = &[
    "start",
    "done",
    "status",
    "reset",
    "add",
    "add-phase",
    "move",
    "edit",
    "look-defer",
    "look-clear",
    "heartbeat",
];
// A reader must never observe an event awaiting rollback.
pub(crate) static WRITER: std::sync::RwLock<()> = std::sync::RwLock::new(());
const MAX: usize = 1024 * 1024;
fn reply((status, value): Failure) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [("cache-control", "no-store")],
        Json(value),
    )
        .into_response()
}
async fn handler(State(hub): State<Arc<Hub>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let raw = to_bytes(body, MAX).await;
    let answer = tokio::task::spawn_blocking(move || {
        let method = parts.method.as_str();
        let path = parts.uri.path();
        if matches!(
            (method, path),
            ("GET" | "POST", "/api/admin/access")
                | (
                    "POST",
                    "/api/credentials" | "/api/admin/tokens" | "/api/admin/projects"
                )
        ) {
            let bytes = raw.map_err(|_| error(400, "Invalid request size"))?;
            return admin::handle(
                &hub,
                &parts.headers,
                parts.uri.path_and_query().unwrap().as_str(),
                path,
                (method == "POST").then_some(bytes.as_ref()),
            )
            .map(reply);
        }
        let pieces: Vec<_> = parts.uri.path().split('/').collect();
        let (slug, verb) = match pieces.as_slice() {
            ["", "api", v @ ("projects" | "stream")] if method == "GET" => ("", *v),
            ["", "api", s, v]
                if !s.is_empty()
                    && ((method == "GET" && READS.contains(v))
                        || (method == "POST" && WRITES.contains(v))) =>
            {
                (*s, *v)
            }
            _ => {
                auth::authenticate(&hub, &parts.headers)?;
                return Err(error(404, "not found"));
            }
        };
        let mut q = Value::Object(
            url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned().into()))
                .collect(),
        );
        let target = parts.uri.path_and_query().unwrap().as_str();
        let user = auth::authorize(&hub, &parts.headers, slug, method == "POST", target)?;
        if verb == "stream" {
            return stream::open(hub, parts.headers, q, user, target.to_owned());
        }
        let data = if verb == "projects" {
            let mut projects = hub.projects()?;
            projects.retain(|p| user.visible(p["slug"].as_str().unwrap_or_default()));
            json!({"projects":projects})
        } else if method == "GET" {
            if verb == "next" {
                if let Some(worker) = user.worker(slug) {
                    q["owner"] = worker.owner.into();
                } else if parts.headers.contains_key("X-TideTable-Proof")
                    || text(&q, &["owner"]).is_some_and(|s| s.starts_with("worker:"))
                {
                    q.as_object_mut().unwrap().remove("owner");
                }
            }
            let mut payload = hub.read(slug, verb, &q)?;
            if matches!(verb, "list" | "sidebar") {
                if let Some(access) = user.client_access(slug) {
                    payload["access"] = access;
                }
            }
            payload
        } else {
            let raw = raw.map_err(|_| error(413, "request body is over 1048576 bytes"))?;
            let mut b: Value = if raw.trim_ascii().is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&raw)
                    .map_err(|e| error(400, format!("invalid JSON body: {e}")))?
            };
            if !b.is_object() {
                return Err(error(400, "JSON body must be an object"));
            }
            user.check_write(slug, verb, &b)?;
            let worker = user.worker(slug);
            if let Some(w) = &worker {
                for key in ["owner", "agent_id", "worker"] {
                    b[key] = json!(w.owner);
                }
                b["actor"] = json!(w.actor);
                if verb == "heartbeat" {
                    for key in ["task", "task_id", "id", "lease_expires_at"] {
                        b.as_object_mut().unwrap().remove(key);
                    }
                }
            } else if ["owner", "actor", "agent_id", "agent"]
                .iter()
                .any(|k| text(&b, &[k]).is_some_and(|s| s.starts_with("worker:")))
            {
                return Err(error(403, "Reserved worker identity"));
            }
            let path = hub.path(slug)?;
            crate::mutations::hub::write(&path, &hub.sessions, slug, verb, &b, worker.as_ref())?
        };
        Ok(reply((200, data)))
    })
    .await;
    answer
        .unwrap_or_else(|e| Err(internal(e)))
        .unwrap_or_else(reply)
}
pub(super) fn resolve(registry: &Path, p: &Value) -> Option<PathBuf> {
    let raw = PathBuf::from(p["todo_path"].as_str().filter(|s| !s.is_empty())?);
    if raw.is_absolute() {
        return Some(raw);
    }
    let cwd = env::current_dir().ok()?.join(&raw);
    let dir = registry.parent()?;
    Some(
        [
            cwd.clone(),
            dir.parent().unwrap_or(dir).join(&raw),
            dir.join(raw),
        ]
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or(cwd),
    )
}
impl Hub {
    fn projects(&self) -> Api<Vec<Value>> {
        Ok(admin::registry(&self.registry).map_err(disk)?["projects"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }
    fn path(&self, slug: &str) -> Api<PathBuf> {
        self.projects()?
            .iter()
            .find(|p| p["slug"] == slug)
            .and_then(|p| resolve(&self.registry, p))
            .ok_or_else(|| error(404, format!("unknown slug: {slug}")))
    }
    fn read(&self, slug: &str, v: &str, q: &Value) -> Api {
        let _read = WRITER.read().map_err(internal)?;
        let path = self.path(slug)?;
        let todo = Todo::load(&path).map_err(disk)?;
        let tiers = || Tiers::resolve(&todo, &path).map_err(disk);
        let disjoint = yes(&q["disjoint"]);
        let dim = |k: &str, default: i32| {
            string(&q[k])
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|n| *n > 0)
                .unwrap_or(default)
        };
        Ok(match v {
            "base" => json!({"slug":slug,"base":events::read_events(&path).map_err(disk)?.len()}),
            "sessions" => json!({"slug":slug,"sessions":sessions::list(&self.sessions,slug)?}),
            "list" => commands::list(&todo).json,
            "ready" => commands::ready(&todo, &tiers()?, disjoint).json,
            "next" => {
                let out = commands::next(
                    &todo,
                    &tiers()?,
                    &text(q, &["owner"]).unwrap_or_else(default_owner),
                    !off(&string(&q["resume"])),
                    disjoint,
                );
                if out.exit_code != 0 {
                    return Err((404, out.json));
                }
                out.json
            }
            "parallel" => commands::parallel(&todo, &tiers()?).json,
            "look-queue" => commands::look_queue(&todo).json,
            "sidebar" => {
                commands::sidebar(&path, dim("width", 80), dim("height", 40))
                    .map_err(disk)?
                    .json
            }
            "history" => {
                commands::history(
                    &path,
                    text(q, &["task"]).as_deref(),
                    string(&q["limit"])
                        .trim()
                        .parse::<i64>()
                        .unwrap_or(50)
                        .max(0) as usize,
                )
                .map_err(disk)?
                .json
            }
            "conflicts" => commands::conflicts(&path).map_err(disk)?.json,
            "deps" => {
                let id = text(q, &["task", "task_id"])
                    .ok_or_else(|| error(400, "missing ?task=<id>"))?;
                let out = commands::deps(&todo, &id);
                if out.exit_code != 0 {
                    return Err(error(404, format!("task {id} not found")));
                }
                out.json
            }
            "validate" => {
                let mut findings = validation::semantic_errors(&todo);
                let mut schema = "ok";
                if let Some((msg, _)) = validation::schema_error(&json!(todo.data())) {
                    schema = "invalid";
                    findings.errors.insert(0, format!("schema: {msg}"));
                }
                let ok = findings.errors.is_empty();
                let result = json!({"schema":schema,"errors":findings.errors,"warnings":findings.warnings,"ok":ok});
                if !ok {
                    return Err((422, result));
                }
                result
            }
            _ => return Err(error(404, "not found")),
        })
    }
}
