use super::*;
use crate::{sys, time, utc_now};
use rusqlite::{params, Connection, Row, TransactionBehavior};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS sessions (
 agent_id TEXT NOT NULL,slug TEXT NOT NULL,task_id TEXT,repo TEXT,branch TEXT,
 worktree TEXT,host TEXT,model TEXT,detail TEXT,last_seen TEXT NOT NULL,
 lease_expires_at TEXT,PRIMARY KEY(slug,agent_id));
 CREATE INDEX IF NOT EXISTS idx_sessions_slug_seen ON sessions(slug,last_seen);";
const COLUMNS: &str =
    "agent_id,slug,task_id,repo,branch,worktree,host,model,detail,last_seen,lease_expires_at";
fn row(r: &Row) -> rusqlite::Result<Value> {
    let mut out = json!({});
    for k in COLUMNS.split(',') {
        out[k] = json!(r.get::<_, Option<String>>(k)?);
    }
    out["stale"] = json!(out["last_seen"]
        .as_str()
        .and_then(time::parse_ts)
        .is_none_or(|(s, n)| time::now() > (s + 180, n)));
    Ok(out)
}

pub(super) fn list(path: &Path, slug: &str) -> Api<Vec<Value>> {
    if !path.is_file() {
        return Ok(vec![]);
    }
    let db = Connection::open(path).map_err(internal)?;
    let mut stmt = db
        .prepare("SELECT * FROM sessions WHERE slug=? ORDER BY last_seen DESC,agent_id")
        .map_err(internal)?;
    let rows = stmt.query_map([slug], row).map_err(internal)?;
    rows.collect::<rusqlite::Result<_>>().map_err(internal)
}

pub(crate) fn update(
    path: &Path,
    slug: &str,
    agent: &str,
    b: &Value,
    lease: Option<String>,
    release: bool,
) -> Api {
    crate::json::create_parent(path).map_err(internal)?;
    let mut db = Connection::open(path).map_err(internal)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let old: bool = tx
        .query_row(
            "SELECT count(*)=1 AND max(name)='agent_id' FROM
        pragma_table_info('sessions') WHERE pk>0",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if old {
        tx.execute_batch(
            "ALTER TABLE sessions RENAME TO sessions_by_agent;DROP INDEX IF EXISTS
        idx_sessions_slug_seen;",
        )
        .map_err(internal)?;
    }
    tx.execute_batch(SCHEMA).map_err(internal)?;
    if old {
        tx.execute_batch(&format!(
            "INSERT INTO sessions ({COLUMNS}) SELECT {COLUMNS} FROM sessions_by_agent
        WHERE slug IS NOT NULL;DROP TABLE sessions_by_agent;"
        ))
        .map_err(internal)?;
    }
    let result = if release {
        tx.execute(
            "UPDATE sessions SET task_id=NULL,lease_expires_at=NULL,last_seen=? WHERE slug=? AND agent_id=? AND (?4 IS NULL OR task_id=?4)",
            params![utc_now(), slug, agent, text(b, &["task", "task_id", "id"])],
        )
        .map_err(internal)?;
        Value::Null
    } else {
        let val = |k| text(b, &[k]);
        tx.execute(
            &format!(
                "INSERT INTO sessions ({COLUMNS}) VALUES(?,?,?,?,?,?,?,?,?,?,?)
 ON CONFLICT(slug,agent_id) DO UPDATE SET
 task_id=coalesce(excluded.task_id,task_id),repo=coalesce(excluded.repo,repo),
 branch=coalesce(excluded.branch,branch),worktree=coalesce(excluded.worktree,worktree),
 host=coalesce(excluded.host,host),model=coalesce(excluded.model,model),
 detail=coalesce(excluded.detail,detail),last_seen=excluded.last_seen,
 lease_expires_at=coalesce(excluded.lease_expires_at,lease_expires_at)"
            ),
            params![
                agent,
                slug,
                text(b, &["task", "task_id", "id"]),
                val("repo"),
                val("branch"),
                val("worktree"),
                val("host").unwrap_or_else(sys::hostname),
                val("model"),
                val("detail"),
                utc_now(),
                lease
            ],
        )
        .map_err(internal)?;
        tx.query_row(
            "SELECT * FROM sessions WHERE slug=? AND agent_id=?",
            [slug, agent],
            row,
        )
        .map_err(internal)?
    };
    tx.commit().map_err(internal)?;
    Ok(result)
}
