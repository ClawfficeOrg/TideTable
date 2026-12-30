//! Optional read model. Run separately, with a caller-owned database connection.
//! Never consult the projection when making a scheduling or authorization decision.
use super::*;
use postgres::types::ToSql;
use rusqlite::params_from_iter;
use std::collections::HashSet;
type DbResult<T> = Result<T, Box<dyn std::error::Error>>;

pub enum Database<'a> {
    Sqlite(&'a mut rusqlite::Connection),
    Postgres(&'a mut postgres::Client),
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS tasks_snap(
 slug TEXT NOT NULL,task_id TEXT NOT NULL,phase_id TEXT NOT NULL,status TEXT NOT NULL,
 title TEXT NOT NULL,agent_tier TEXT,provider TEXT,model TEXT,touches JSONB NOT NULL DEFAULT '[]',
 updated_seq BIGINT,PRIMARY KEY(slug,task_id));
 CREATE TABLE IF NOT EXISTS events(slug TEXT NOT NULL,seq BIGSERIAL PRIMARY KEY,
 task_id TEXT,kind TEXT NOT NULL,actor TEXT,repo TEXT,branch TEXT,
 at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,payload JSONB NOT NULL DEFAULT '{}');
 CREATE INDEX IF NOT EXISTS idx_events_slug_task ON events(slug,task_id);
 CREATE INDEX IF NOT EXISTS idx_tasks_snap_slug_status ON tasks_snap(slug,status);";
const SNAP:&str="INSERT INTO tasks_snap(slug,task_id,phase_id,status,title,agent_tier,provider,model,touches,updated_seq)
 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::text::jsonb,$10::text::bigint)
 ON CONFLICT(slug,task_id) DO UPDATE SET phase_id=excluded.phase_id,status=excluded.status,
 title=excluded.title,agent_tier=excluded.agent_tier,provider=excluded.provider,
 model=excluded.model,touches=excluded.touches,updated_seq=excluded.updated_seq";
const INSERT: &str = "INSERT INTO events(slug,task_id,kind,actor,repo,branch,at,payload)
 VALUES ($1,$2,$3,$4,$5,$6,$7::text::timestamptz,$8::text::jsonb)";
fn key(raw: &str) -> String {
    if let Ok(mut v) = serde_json::from_str::<Value>(raw) {
        v.sort_all_objects();
        v.to_string()
    } else {
        raw.to_string()
    }
}

impl Database<'_> {
    fn execute(&mut self, sql: &str, values: &[Option<&str>]) -> DbResult<()> {
        match self {
            Self::Sqlite(db) => {
                db.execute(
                    &sql.replace("::text::jsonb", "")
                        .replace("::text::bigint", "")
                        .replace("::text::timestamptz", ""),
                    params_from_iter(values),
                )?;
            }
            Self::Postgres(db) => {
                let args = values
                    .iter()
                    .map(|v| v as &(dyn ToSql + Sync))
                    .collect::<Vec<_>>();
                db.execute(sql, &args)?;
            }
        }
        Ok(())
    }
    fn seen(&mut self, slug: &str) -> DbResult<HashSet<String>> {
        let mut seen = HashSet::new();
        match self {
            Self::Sqlite(db) => {
                db.execute_batch(
                    &SCHEMA
                        .replace("BIGSERIAL PRIMARY KEY", "INTEGER PRIMARY KEY AUTOINCREMENT")
                        .replace("TIMESTAMPTZ", "TEXT")
                        .replace("JSONB", "TEXT"),
                )?;
                let mut q = db.prepare("SELECT payload FROM events WHERE slug=?")?;
                let mut rows = q.query([slug])?;
                while let Some(row) = rows.next()? {
                    seen.insert(key(&row.get::<_, String>(0)?));
                }
            }
            Self::Postgres(db) => {
                db.batch_execute(SCHEMA)?;
                for row in db.query("SELECT payload::text FROM events WHERE slug=$1", &[&slug])? {
                    seen.insert(key(row.get(0)));
                }
            }
        }
        Ok(seen)
    }
    fn project(&mut self, path: &Path, slug: &str, seq: Option<i64>) -> DbResult<Value> {
        let (todo, events) = {
            let _guard = WRITER.read().map_err(|_| "writer unavailable")?;
            (Todo::load(path)?, events::read_events(path)?)
        };
        let mut seen = self.seen(slug)?;
        let mut count = 0;
        let seq = seq.map(|v| v.to_string());
        for (phase, task) in todo.tasks() {
            let Some(id) = task.id().filter(|s| !s.is_empty()) else {
                continue;
            };
            let field = |k: &str| task.data().get(k).and_then(Value::as_str);
            let touches = match task.data().get("touches") {
                Some(Value::String(s)) => json!([s]),
                Some(v @ Value::Array(_)) => v.clone(),
                _ => json!([]),
            };
            self.execute(
                SNAP,
                &[
                    Some(slug),
                    Some(id),
                    Some(phase.id().unwrap_or("")),
                    Some(field("status").unwrap_or("")),
                    Some(task.title().unwrap_or("")),
                    field("agent"),
                    field("provider"),
                    field("model"),
                    Some(&touches.to_string()),
                    seq.as_deref(),
                ],
            )?;
            count += 1;
        }
        let mut inserted = 0;
        for event in events {
            let mut v = Value::Object(event);
            v.sort_all_objects();
            let payload = v.to_string();
            if !seen.insert(payload.clone()) {
                continue;
            }
            let field = |k: &str| v[k].as_str().filter(|s| !s.is_empty());
            self.execute(
                INSERT,
                &[
                    Some(slug),
                    field("task").or_else(|| field("task_id")),
                    Some(field("event").or_else(|| field("kind")).unwrap_or("event")),
                    field("owner").or_else(|| field("actor")),
                    field("repo"),
                    field("branch"),
                    field("at"),
                    Some(&payload),
                ],
            )?;
            inserted += 1;
        }
        Ok(json!({"tasks":count,"events":inserted}))
    }
}
/// A broken checkout is reported under its own slug and cannot stop the other mirrors.
pub fn project_once(
    registry: &Path,
    mut db: Database<'_>,
    seq: Option<i64>,
) -> crate::Result<Value> {
    let mut out = json!({});
    let registry_data = admin::registry(registry)?;
    for p in registry_data["projects"].as_array().into_iter().flatten() {
        let Some(slug) = p["slug"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let result = resolve(registry, p)
            .ok_or_else(|| Box::<dyn std::error::Error>::from("missing todo_path"))
            .and_then(|path| db.project(&path, slug, seq));
        out[slug] = result.unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}));
    }
    Ok(out)
}
