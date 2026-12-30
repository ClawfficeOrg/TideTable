//! Administrative endpoints have a separate trust boundary. A project bearer
//! cannot mint credentials, register a project or administer memberships.
mod credentials;
mod membership;
use super::*;
use crate::{json::with_suffix, utc_now, FileLock};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{fs, io::Write};
use subtle::ConstantTimeEq;

pub(super) fn registry(path: &Path) -> crate::Result<Value> {
    for _ in 0..4 {
        match read_json(path) {
            Err(Error::Json { .. }) => {
                if let Ok(v) = read_json(with_suffix(path, ".pending")) {
                    return Ok(v);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            other => return other,
        }
    }
    read_json(path)
}

fn register(h: &Hub, b: &Value) -> Api {
    let _guard = WRITER.write().map_err(internal)?;
    let path = &h.registry;
    let _lock = FileLock::acquire(path).map_err(disk)?;
    let mut data = registry(path).map_err(disk)?;
    let slug = b["slug"].as_str().unwrap_or_default();
    if !regex::Regex::new("^[a-z0-9][a-z0-9-]{0,62}$")
        .unwrap()
        .is_match(slug)
    {
        return Err(error(
            400,
            "slug must be lowercase letters, digits and dashes, 1-63 characters",
        ));
    }
    if data.get("projects").is_none() {
        data["projects"] = json!([])
    }
    let projects = data["projects"]
        .as_array_mut()
        .ok_or_else(|| internal(()))?;
    if projects.iter().any(|p| p["slug"] == slug) {
        return Err(error(
            409,
            format!("project slug '{slug}' is already registered"),
        ));
    }
    let name = b["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error(400, "name must be a non-empty string"))?;
    let url = b["repo_url"]
        .as_str()
        .filter(|s| s.starts_with("https://"))
        .ok_or_else(|| error(400, "repo_url must be an https URL"))?;
    let default = format!("projects/{slug}/todo.json");
    let todo = b
        .get("todo_path")
        .filter(|v| !v.is_null() && *v != "")
        .map_or(Some(default.as_str()), Value::as_str)
        .filter(|s| {
            !s.starts_with('/') && !s.contains(['\\', ':']) && !s.split('/').any(|p| p == "..")
        })
        .ok_or_else(|| {
            error(
                400,
                "todo_path must be a relative path inside the projects directory",
            )
        })?;
    let branch = b
        .get("default_branch")
        .filter(|v| !v.is_null() && *v != "")
        .map_or(Some("main"), Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error(400, "default_branch must be a non-empty string"))?;
    let entry =
        json!({"slug":slug,"name":name,"repo_url":url,"todo_path":todo,"default_branch":branch});
    projects.push(entry.clone());
    // Preserve the inode of a Docker single-file bind mount. Readers can use
    // the complete pending copy until the last byte of the registry is durable.
    let pending = with_suffix(path, ".pending");
    let failed = || error(503, "the hub could not write its files; nothing was saved");
    crate::json::write_json(&data, &pending).map_err(|_| failed())?;
    let mut bytes = serde_json::to_vec_pretty(&data).map_err(internal)?;
    bytes.push(b'\n');
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|_| failed())?;
    file.write_all(&bytes)
        .and_then(|_| file.set_len(bytes.len() as u64))
        .and_then(|_| file.sync_all())
        .map_err(|_| failed())?;
    let _ = fs::remove_file(pending);
    Ok(entry)
}

fn valid_hex(v: &str, n: usize) -> bool {
    v.len() == n
        && v.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn access(h: &Hub) -> Api<Connection> {
    let mut db = Connection::open(h.registry.with_file_name("access.sqlite")).map_err(internal)?;
    db.execute_batch(concat!(
        "PRAGMA foreign_keys=ON;",
        include_str!("access.sql")
    ))
    .map_err(internal)?;
    if !db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM migrations WHERE name='readers')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(internal)?
    {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(internal)?;
        if tx
            .execute("INSERT OR IGNORE INTO migrations VALUES('readers')", [])
            .map_err(internal)?
            > 0
        {
            let raw = env::var("TK_DASHBOARD_READERS").unwrap_or_default();
            if !raw.is_empty() {
                let readers: std::collections::BTreeMap<
                    String,
                    std::collections::BTreeSet<String>,
                > = serde_json::from_str(&raw).map_err(internal)?;
                for (uid, projects) in readers {
                    if !valid_hex(&uid, 64) {
                        return Err(internal(()));
                    }
                    tx.execute(
                        "INSERT INTO users VALUES(?,?,'active',0)",
                        [&uid, &uid[..12]],
                    )
                    .map_err(internal)?;
                    for p in projects {
                        if p.is_empty() {
                            return Err(internal(()));
                        }
                        tx.execute("INSERT INTO grants VALUES(?,?,'Viewer')", [&uid, &p])
                            .map_err(internal)?;
                        tx.execute(
                            "INSERT INTO audit(at,actor,action,target,project,detail)
        VALUES(?,'migration','import',?,?,'Viewer')",
                            params![utc_now(), uid, p],
                        )
                        .map_err(internal)?;
                    }
                }
            }
        }
        tx.commit().map_err(internal)?;
    }
    Ok(db)
}

fn rows(db: &Connection, sql: &str, args: impl rusqlite::Params) -> Api<Vec<Value>> {
    let mut stmt = db.prepare(sql).map_err(internal)?;
    let names = stmt
        .column_names()
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
    let mut result = vec![];
    let mut cursor = stmt.query(args).map_err(internal)?;
    while let Some(row) = cursor.next().map_err(internal)? {
        let mut out = json!({});
        for (i, k) in names.iter().enumerate() {
            out[k] = if k == "admin" {
                json!(row.get::<_, i64>(i).map_err(internal)?)
            } else {
                json!(row.get::<_, Option<String>>(i).map_err(internal)?)
            };
        }
        result.push(out)
    }
    Ok(result)
}

struct RequestContext<'a> {
    db: &'a Connection,
    actor: &'a str,
    projects: Vec<String>,
    nonce: &'a str,
    admin: bool,
    status: String,
}

impl RequestContext<'_> {
    fn audit(&self, action: &str, target: &str, project: &str, detail: &str) -> Api {
        self.db
            .execute(
                "INSERT INTO audit(at,actor,action,target,project,detail,request_id)
        VALUES(?,?,?,?,?,?,?)",
                params![
                    utc_now(),
                    self.actor,
                    action,
                    target,
                    project,
                    detail,
                    self.nonce
                ],
            )
            .map_err(internal)?;
        Ok(json!({"ok":true}))
    }
    fn check_nonce(&self) -> Api<()> {
        if self
            .db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM audit WHERE request_id=?)",
                [self.nonce],
                |r| r.get::<_, bool>(0),
            )
            .map_err(internal)?
        {
            return Err(error(409, "Request already applied"));
        }
        Ok(())
    }
    fn require_admin(&self) -> Api<()> {
        if !self.admin {
            return Err(error(403, "Administrator access required"));
        }
        Ok(())
    }
}

pub(super) fn handle(
    h: &Hub,
    headers: &HeaderMap,
    target: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Api<Failure> {
    if matches!(path, "/api/admin/tokens" | "/api/admin/projects") {
        if path.ends_with("tokens")
            && env::var("TK_MULTI_USER").is_ok_and(|v| !v.trim().is_empty() && !off(&v))
        {
            return Err(error(403, "Use dashboard Credentials in multi-user mode"));
        }
        let token = headers
            .get("authorization")
            .and_then(|s| s.to_str().ok())
            .and_then(|s| s.split_once(' '))
            .filter(|(s, _)| s.eq_ignore_ascii_case("bearer"))
            .map(|(_, v)| v.trim())
            .unwrap_or_default();
        if token.is_empty()
            || !env::var("TK_API_TOKEN")
                .is_ok_and(|v| bool::from(v.as_bytes().ct_eq(token.as_bytes())))
        {
            return Err(error(401, "unauthorized"));
        }
        let raw = body.unwrap_or_default();
        let b = if raw.trim_ascii().is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(raw).map_err(|_| error(400, "invalid JSON body"))?
        };
        if !b.is_object() {
            return Err(error(400, "body must be a JSON object"));
        }
        let result = if path.ends_with("projects") {
            register(h, &b)?
        } else {
            credentials::mint(h, &b)?
        };
        return Ok((201, result));
    }
    if body.is_some_and(|raw| {
        raw.is_empty() || raw.len() > 8192 || headers.contains_key("transfer-encoding")
    }) {
        return Err(error(400, "Invalid request size"));
    }
    let proof = headers
        .get("x-tidetable-proof")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let actor = auth::verify(proof, target, body)
        .filter(|_| !headers.contains_key("authorization"))
        .ok_or_else(|| error(401, "Signed dashboard request required"))?;
    let data = body
        .map(serde_json::from_slice::<Value>)
        .transpose()
        .map_err(|_| error(400, "Invalid JSON"))?;
    let projects = h
        .projects()?
        .iter()
        .filter_map(|p| p["slug"].as_str().map(String::from))
        .collect();
    let mut db = access(h)?;
    if path == "/api/credentials" {
        credentials::init(h)?;
        if h.tokens.canonicalize().map_err(internal)?
            != h.registry
                .with_file_name("access.sqlite")
                .canonicalize()
                .map_err(internal)?
        {
            db.execute(
                "ATTACH DATABASE ? AS credentials",
                [h.tokens.to_string_lossy()],
            )
            .map_err(internal)?;
        }
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let (status, admin): (String, bool) = tx
        .query_row("SELECT status,admin FROM users WHERE id=?", [&actor], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(internal)?
        .unwrap_or_default();
    if status == "disabled" {
        return Err(error(401, "Account disabled"));
    }
    let ctx = RequestContext {
        db: &tx,
        actor: &actor,
        projects,
        nonce: proof.split_once('.').unwrap().1,
        admin: admin && status == "active",
        status,
    };
    let result = match data {
        None => ctx.overview()?,
        Some(v) if path == "/api/credentials" => ctx.manage(&v)?,
        Some(v) => ctx.change(&v)?,
    };
    tx.commit().map_err(internal)?;
    Ok((200, result))
}
