use super::*;
use sha2::{Digest, Sha256};

pub(super) fn init(h: &Hub) -> Api<Connection> {
    crate::json::create_parent(&h.tokens).map_err(internal)?;
    let mut db = Connection::open(&h.tokens).map_err(internal)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    tx.execute_batch(include_str!("../tokens.sql"))
        .map_err(internal)?;
    if !tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('machine_tokens') WHERE
        name='principal')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(internal)?
    {
        tx.execute("ALTER TABLE machine_tokens ADD COLUMN principal TEXT", [])
            .map_err(internal)?;
    }
    tx.commit().map_err(internal)?;
    Ok(db)
}

fn issue(
    db: &Connection,
    slugs: &[String],
    scopes: &[String],
    days: Option<f64>,
    principal: Option<&str>,
) -> Api {
    let mut bytes = [0u8; 36];
    getrandom::fill(&mut bytes).map_err(internal)?;
    let prefix = auth::hex(&bytes[..4]);
    let secret = auth::hex(&bytes[4..28]);
    let id = auth::hex(&bytes[28..]);
    let hash = auth::hex(&Sha256::digest(secret.as_bytes()));
    let exp = days
        .map(|n| {
            chrono::TimeDelta::try_seconds((n * 86400.) as i64)
                .and_then(|delta| chrono::Utc::now().checked_add_signed(delta))
                .map(|v| v.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                .ok_or_else(|| error(400, "invalid expiry"))
        })
        .transpose()?;
    db.execute(
        "INSERT INTO
        machine_tokens(id,prefix,hash,slugs,scopes,expires_at,revoked,created_at,principal)
        VALUES(?,?,?,?,?,?,0,?,?)",
        params![
            id,
            prefix,
            hash,
            json!(slugs).to_string(),
            json!(scopes).to_string(),
            exp,
            utc_now(),
            principal
        ],
    )
    .map_err(internal)?;
    Ok(json!({"prefix":prefix,"token":format!("tk_{prefix}.{secret}")}))
}

fn strings(v: &Value) -> Vec<String> {
    serde_json::from_value(v.clone()).unwrap_or_default()
}

pub(super) fn mint(h: &Hub, b: &Value) -> Api {
    let slugs = strings(&b["slugs"]);
    if slugs.is_empty() || slugs.iter().any(String::is_empty) {
        return Err(error(
            400,
            "slugs must be a non-empty list of project slugs",
        ));
    }
    let scopes = b["scopes"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| error(400, "scopes must be a non-empty list: read, write or *"))?;
    for v in scopes {
        if !matches!(v.as_str(), Some("read" | "write" | "*")) {
            return Err(error(
                400,
                format!(
                    "unknown scope {}; use read, write or *",
                    crate::validation::repr(v)
                ),
            ));
        }
    }
    let days = b.get("days").cloned().unwrap_or(json!(90));
    if !days.is_null() && !days.as_f64().is_some_and(|d| d > 0.) {
        return Err(error(
            400,
            "days must be a positive number, or null for no expiry",
        ));
    }
    let projects = h.projects()?;
    for s in &slugs {
        if !projects.iter().any(|p| p["slug"] == *s) {
            return Err(error(
                400,
                format!("unknown project slug '{s}'; add it to the registry first"),
            ));
        }
    }
    let result = issue(
        &init(h)?,
        &slugs,
        &strings(&b["scopes"]),
        days.as_f64(),
        None,
    )?;
    Ok(json!({"token":result["token"],"slugs":slugs,"scopes":scopes,"expires_days":days}))
}

fn can_write(roles: &[String]) -> bool {
    roles
        .iter()
        .any(|r| matches!(r.as_str(), "Maintainer" | "Developer" | "Agent"))
}

impl RequestContext<'_> {
    fn inventory(&self) -> Api {
        let mut principals = vec![self.actor.to_owned()];
        let mut projects = vec![];
        if self.admin {
            projects = self.projects.clone();
            projects.sort();
            projects.dedup();
            for r in rows(self.db, "SELECT id FROM agents ORDER BY id", [])? {
                principals.push(string(&r["id"]))
            }
        }
        let mut grants = json!({});
        for p in principals {
            let mut visible = json!({});
            for (s, roles) in auth::live_roles(self.db, &p).ok_or_else(|| internal(()))? {
                if self.projects.contains(&s) {
                    visible[s] = can_write(&roles).into()
                }
            }
            grants[p] = visible;
        }
        let mut credentials = rows(
            self.db,
            "SELECT principal,prefix,slugs,scopes,expires_at FROM machine_tokens WHERE
        revoked=0 AND (principal=? OR ?) ORDER BY created_at DESC",
            params![self.actor, self.admin],
        )?;
        for row in &mut credentials {
            for k in ["slugs", "scopes"] {
                row[k] = serde_json::from_str(&string(&row[k])).map_err(internal)?
            }
        }
        Ok(
            json!({"actor":self.actor,"admin":self.admin,"projects":projects,"grants":grants,"credentials":credentials}),
        )
    }
    pub(super) fn manage(&self, b: &Value) -> Api {
        if !b.is_object() {
            return Err(error(400, "Expected a credential request"));
        }
        if self.status != "active" {
            return Err(error(403, "Active membership required"));
        }
        let action = b["action"].as_str().unwrap_or_default();
        if action == "list" {
            return self.inventory();
        }
        self.check_nonce()?;
        let db = self.db;
        if action == "grant-agent" {
            self.require_admin()?;
            let name = b["name"].as_str().unwrap_or_default();
            let project = b["project"].as_str().unwrap_or_default();
            if !regex::Regex::new("^[a-z0-9][a-z0-9_-]{0,47}$")
                .unwrap()
                .is_match(name)
                || !self.projects.iter().any(|p| p == project)
            {
                return Err(error(400, "Invalid service agent or project"));
            }
            let target = format!("agent:{name}");
            db.execute("INSERT OR IGNORE INTO agents VALUES(?)", [&target])
                .map_err(internal)?;
            db.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,?,'Agent')",
                [&target, project],
            )
            .map_err(internal)?;
            return self.audit(action, &target, project, "Agent");
        }
        if !matches!(action, "issue" | "rotate" | "revoke") {
            return Err(error(400, "Unknown credential action"));
        }
        let prefix = b["prefix"].as_str().unwrap_or("");
        let (target, slugs, scopes) = if action == "issue" {
            (
                b.get("principal").map_or_else(
                    || self.actor.into(),
                    |v| v.as_str().unwrap_or("").to_string(),
                ),
                strings(&b["slugs"]),
                strings(&b["scopes"]),
            )
        } else {
            if !valid_hex(prefix, 8) {
                return Err(error(400, "Provide the public prefix only"));
            }
            let row = rows(
                db,
                "SELECT principal,slugs,scopes FROM machine_tokens WHERE prefix=? AND
        revoked=0 AND (principal=? OR ?)",
                params![prefix, self.actor, self.admin],
            )?
            .pop()
            .ok_or_else(|| error(404, "Active credential not found"))?;
            let target = row["principal"].as_str().unwrap_or("legacy").to_owned();
            let slugs: Vec<String> =
                serde_json::from_str(&string(&row["slugs"])).map_err(internal)?;
            let scopes = serde_json::from_str(&string(&row["scopes"])).map_err(internal)?;
            db.execute(
                "UPDATE machine_tokens SET revoked=1 WHERE prefix=?",
                [prefix],
            )
            .map_err(internal)?;
            if action == "revoke" {
                return self.audit(action, &target, &slugs.join(","), prefix);
            }
            (target, slugs, scopes)
        };
        if target != self.actor && !(self.admin && target.starts_with("agent:")) {
            return Err(error(
                403,
                "Only the owner can issue or rotate a personal credential",
            ));
        }
        let days = b.get("days").map_or(90, |v| v.as_u64().unwrap_or(0));
        if !(1..=365).contains(&days)
            || slugs.is_empty()
            || !slugs.iter().all(|s| self.projects.contains(s))
            || scopes.is_empty()
            || !scopes
                .iter()
                .all(|s| matches!(s.as_str(), "read" | "write"))
        {
            return Err(error(
                400,
                "Choose registered projects, read/write scopes and 1–365 days",
            ));
        }
        let roles = auth::live_roles(db, &target).ok_or_else(|| internal(()))?;
        let write = scopes.iter().any(|s| s == "write");
        if slugs
            .iter()
            .any(|s| roles.get(s).is_none_or(|r| write && !can_write(r)))
        {
            return Err(error(403, "Credential exceeds current project permissions"));
        }
        let result = issue(db, &slugs, &scopes, Some(days as f64), Some(&target))?;
        let mut detail = format!("{} {} {days}d", string(&result["prefix"]), scopes.join(","));
        if action == "rotate" {
            detail = format!("{prefix} → {detail}")
        }
        self.audit(action, &target, &slugs.join(","), &detail)?;
        Ok(result)
    }
}
