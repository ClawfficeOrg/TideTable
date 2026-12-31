use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use subtle::ConstantTimeEq;

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut out, "{b:02x}").unwrap();
    }
    out
}

pub(super) type Grants = HashMap<String, Vec<String>>;
#[derive(Default)]
pub(super) struct User {
    pub slugs: Option<Vec<String>>,
    scopes: Vec<String>,
    principal: Option<String>,
    credential_id: String,
    roles: Grants,
}

pub(super) fn forbidden() -> Failure {
    error(403, "forbidden for this project/scope")
}

impl User {
    pub fn visible(&self, s: &str) -> bool {
        self.slugs.as_ref().is_none_or(|l| l.iter().any(|x| x == s))
    }
    fn has(&self, s: &str, roles: &[&str]) -> bool {
        self.roles
            .get(s)
            .is_some_and(|l| l.iter().any(|r| roles.contains(&r.as_str())))
    }
    pub fn check_write(&self, s: &str, v: &str, b: &Value) -> Api<()> {
        if self.principal.is_none() || self.has(s, &["Maintainer"]) {
            return Ok(());
        }
        if !yes(&b["force"])
            && (matches!(v, "start" | "done" | "reset" | "look-defer" | "heartbeat")
                || v == "look-clear" && self.has(s, &["Developer"]))
        {
            return Ok(());
        }
        Err(error(403, "Missing project permission"))
    }
    pub fn client_access(&self, slug: &str) -> Option<Value> {
        self.slugs.as_ref()?;
        let mut roles = self.roles.get(slug).cloned().unwrap_or_default();
        roles.sort();
        let writable = self.scopes.iter().any(|s| s == "write" || s == "*")
            && (self.principal.is_none() || self.has(slug, &["Developer", "Agent", "Maintainer"]));
        let mut actions: Vec<_> = WRITES
            .iter()
            .copied()
            .filter(|v| writable && self.check_write(slug, v, &Value::Null).is_ok())
            .collect();
        actions.sort();
        Some(
            json!({"principal":self.principal, "roles":roles, "actions":actions,
            "worker":self.worker(slug).map(|w| w.owner)}),
        )
    }
    pub fn worker(&self, slug: &str) -> Option<Worker> {
        let actor = self.principal.as_ref()?;
        if self.credential_id.is_empty() {
            return None;
        }
        Some(Worker {
            actor: actor.clone(),
            owner: format!("worker:{actor}/{slug}/{}", self.credential_id),
            maintainer: self.has(slug, &["Maintainer"]),
        })
    }
}

fn grants(h: &Hub, p: &str) -> Option<Grants> {
    let mut db = super::admin::access(h).ok()?;
    let tx = db.transaction().ok()?;
    live_roles(&tx, p)
}

pub(super) fn live_roles(tx: &Connection, p: &str) -> Option<Grants> {
    let mut out = Grants::new();
    let query = if p.starts_with("agent:") {
        "SELECT project,role FROM grants WHERE target=?1 AND role='Agent'"
    } else {
        let status: Option<String> = tx
            .query_row("SELECT status FROM users WHERE id=?1", [p], |r| r.get(0))
            .optional()
            .ok()?;
        match status.as_deref() {
            Some("disabled") => return None,
            Some("active") => {}
            _ => return Some(out),
        }
        "SELECT DISTINCT project,role FROM grants WHERE target=?1 OR target IN
        (SELECT team FROM members WHERE user=?1) ORDER BY project,role"
    };
    let mut stmt = tx.prepare(query).ok()?;
    let mut rows = stmt.query([p]).ok()?;
    while let Some(row) = rows.next().ok()? {
        out.entry(row.get(0).ok()?)
            .or_default()
            .push(row.get(1).ok()?);
    }
    Some(out)
}

fn machine(h: &Hub, token: &str, strict: bool) -> Option<User> {
    let (head, secret) = token.rsplit_once('.')?;
    let prefix = head.trim().rsplit('_').next()?;
    if prefix.is_empty() || secret.trim().is_empty() {
        return None;
    }
    let db = Connection::open_with_flags(&h.tokens, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let mut stmt = db
        .prepare("SELECT * FROM machine_tokens WHERE prefix=?1")
        .ok()?;
    let mut rows = stmt.query([prefix]).ok()?;
    let r = rows.next().ok()??;
    let principal: Option<String> = if r.as_ref().column_index("principal").is_ok() {
        r.get("principal").ok()?
    } else {
        None
    };
    if r.get::<_, bool>("revoked").ok()? || strict && principal.as_deref().is_none_or(str::is_empty)
    {
        return None;
    }
    let hash: String = r.get("hash").ok()?;
    if !bool::from(
        hash.as_bytes()
            .ct_eq(hex(&Sha256::digest(secret.trim().as_bytes())).as_bytes()),
    ) {
        return None;
    }
    if let Some(exp) = r.get::<_, Option<String>>("expires_at").ok()? {
        if chrono::DateTime::parse_from_rfc3339(&exp).ok()? <= chrono::Utc::now() {
            return None;
        }
    }
    let items = |k: &str| serde_json::from_str::<Vec<String>>(&r.get::<_, String>(k).ok()?).ok();
    let mut slugs = items("slugs")?;
    let mut roles = Grants::new();
    if let Some(p) = &principal {
        roles = grants(h, p)?;
        slugs.retain(|s| roles.contains_key(s));
    }
    Some(User {
        slugs: Some(slugs),
        scopes: items("scopes")?,
        roles,
        credential_id: r.get("id").ok()?,
        principal,
    })
}

pub(super) fn authenticate(h: &Hub, headers: &HeaderMap) -> Api<User> {
    let denied = || error(401, "unauthorized");
    let (scheme, token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .ok_or_else(denied)?;
    let token = token.trim();
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return Err(denied());
    }
    let strict = env::var("TK_MULTI_USER").is_ok_and(|v| !v.trim().is_empty() && !off(&v));
    if let Some(user) = machine(h, token, strict) {
        return Ok(user);
    }
    if !strict
        && env::var("TK_API_TOKEN").is_ok_and(|v| bool::from(v.as_bytes().ct_eq(token.as_bytes())))
    {
        return Ok(User::default());
    }
    Err(denied())
}

pub(super) fn verify(proof: &str, target: &str, body: Option<&[u8]>) -> Option<String> {
    let key = env::var("TK_DASHBOARD_KEY").ok()?;
    if key.chars().count() < 32 || proof.len() > 4096 {
        return None;
    }
    let (payload, sig) = proof.split_once('.')?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).ok()?;
    let message = if let Some(raw) = body {
        format!("POST\n{target}\n{payload}\n{}", hex(&Sha256::digest(raw)))
    } else {
        format!("GET\n{target}\n{payload}")
    };
    mac.update(message.as_bytes());
    let expected = hex(&mac.finalize().into_bytes());
    if !bool::from(expected.as_bytes().ct_eq(sig.as_bytes())) {
        return None;
    }
    let c: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    let iss = c["iss"].as_str()?;
    let valid = env::var("AUTHENTIK_ISSUER").is_ok_and(|v| !v.is_empty() && v == iss)
        || env::var("TK_TIDEPOOL_URL")
            .is_ok_and(|v| v.starts_with("https://") && format!("tidepool:{v}") == iss);
    let now = chrono::Utc::now().timestamp();
    let sub = c["sub"].as_str()?;
    if !valid
        || c["aud"] != "tidetable-hub"
        || !(now + 1..=now + 30).contains(&c["exp"].as_i64()?)
        || sub.len() != 64
        || !sub
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    Some(sub.to_string())
}

fn dashboard(h: &Hub, proof: &str, target: &str) -> Option<User> {
    let sub = verify(proof, target, None)?;
    let roles = grants(h, &sub)?;
    Some(User {
        slugs: Some(roles.keys().cloned().collect()),
        principal: Some(sub),
        roles,
        scopes: vec!["read".into()],
        ..User::default()
    })
}

pub(super) fn authorize(
    h: &Hub,
    headers: &HeaderMap,
    slug: &str,
    write: bool,
    target: &str,
) -> Api<User> {
    let user = if let Some(proof) = headers.get("x-tidetable-proof") {
        if write || headers.contains_key("authorization") {
            return Err(error(401, "invalid dashboard request"));
        }
        proof
            .to_str()
            .ok()
            .and_then(|v| dashboard(h, v, target))
            .ok_or_else(|| error(401, "invalid dashboard request"))?
    } else {
        authenticate(h, headers)?
    };
    let scope = if write { "write" } else { "read" };
    if (!slug.is_empty() && !user.visible(slug))
        || (user.slugs.is_some() && !user.scopes.iter().any(|s| s == "*" || s == scope))
        || (write
            && user.principal.is_some()
            && !user.has(slug, &["Agent", "Developer", "Maintainer"]))
    {
        return Err(forbidden());
    }
    Ok(user)
}
