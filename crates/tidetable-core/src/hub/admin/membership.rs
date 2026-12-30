use super::*;
const ROLES: [&str; 3] = ["Viewer", "Developer", "Maintainer"];
fn integrity(e: rusqlite::Error) -> Failure {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
        error(409, "Already exists or references a missing user or team")
    } else {
        internal(e)
    }
}

impl RequestContext<'_> {
    fn bootstrap(&self) -> Api<bool> {
        Ok(
            env::var("TK_BOOTSTRAP_ADMIN").is_ok_and(|s| s == self.actor)
                && !self
                    .db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE admin=1)",
                        [],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(internal)?,
        )
    }
    pub(super) fn overview(&self) -> Api {
        if self.bootstrap()? {
            return Ok(json!({"mode":"bootstrap"}));
        }
        if self.status == "invited" {
            return Ok(json!({"mode":"accept"}));
        }
        self.require_admin()?;
        let query = |sql| rows(self.db, sql, []);
        let teams: Vec<_> = query("SELECT id FROM teams ORDER BY id")?
            .into_iter()
            .map(|r| r["id"].clone())
            .collect();
        Ok(
            json!({"mode":"admin","actor":self.actor,"projects":self.projects,"roles":ROLES,
 "users":query("SELECT * FROM users ORDER BY name,id")?,"teams":teams,
 "members":query("SELECT * FROM members ORDER BY team,user")?,
 "grants":query("SELECT * FROM grants ORDER BY project,target")?,
 "audit":query("SELECT at,actor,action,target,project,detail FROM audit ORDER BY seq DESC
        LIMIT 50")?}),
        )
    }
    pub(super) fn change(&self, b: &Value) -> Api {
        if !b
            .as_object()
            .is_some_and(|m| m.values().all(Value::is_string))
        {
            return Err(error(400, "Expected a JSON object with string fields"));
        }
        self.check_nonce()?;
        let db = self.db;
        let field = |k: &str| b[k].as_str().unwrap_or_default();
        let action = field("action");
        let name = field("name").trim();
        let valid_name = (1..=80).contains(&name.chars().count());
        if action == "bootstrap" && self.bootstrap()? {
            if !valid_name {
                return Err(error(400, "Enter a name of up to 80 characters"));
            }
            db.execute(
                "INSERT INTO users VALUES(?,?,'active',1) ON CONFLICT(id) DO UPDATE SET
        name=excluded.name,admin=1",
                [self.actor, name],
            )
            .map_err(integrity)?;
            return self.audit(action, self.actor, "", name);
        }
        if action == "accept" && self.status == "invited" {
            db.execute("UPDATE users SET status='active' WHERE id=?", [self.actor])
                .map_err(integrity)?;
            return self.audit(action, self.actor, "", "");
        }
        self.require_admin()?;
        let target = field("target");
        let mut detail = "";
        let mut project = "";
        match action {
            "invite" => {
                if !valid_hex(target, 64) || !valid_name {
                    return Err(error(
                        400,
                        "Enter a valid account ID and a name of up to 80 characters",
                    ));
                }
                detail = name;
                db.execute("INSERT INTO users VALUES(?,?,'invited',0)", [target, name])
                    .map_err(integrity)?;
            }
            "create-team" => {
                if !regex::Regex::new("^[A-Za-z0-9][A-Za-z0-9 ._-]{0,47}$")
                    .unwrap()
                    .is_match(target)
                {
                    return Err(error(
                        400,
                        "Use a team name of 1–48 letters, numbers, spaces, dots, _ or -",
                    ));
                }
                db.execute("INSERT INTO teams VALUES(?)", [target])
                    .map_err(integrity)?;
            }
            "delete-team" => {
                if db
                    .execute("DELETE FROM teams WHERE id=?", [target])
                    .map_err(integrity)?
                    == 0
                {
                    return Err(error(404, "Unknown team"));
                }
                db.execute("DELETE FROM grants WHERE target=?", [target])
                    .map_err(integrity)?;
            }
            "join" | "leave" => {
                detail = field("team");
                let sql = if action == "join" {
                    "INSERT INTO members VALUES(?,?)"
                } else {
                    "DELETE FROM members WHERE team=? AND user=?"
                };
                if db.execute(sql, [detail, target]).map_err(integrity)? == 0 {
                    return Err(error(404, "Membership not found"));
                }
            }
            "grant" | "revoke" => {
                project = field("project");
                if action == "grant" {
                    detail = field("role");
                    if !ROLES.contains(&detail) || !self.projects.iter().any(|s| s == project) {
                        return Err(error(400, "Unknown project or role"));
                    }
                    if !db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1 UNION SELECT 1 FROM teams
        WHERE id=?1)",[target],|r|r.get::<_,bool>(0)).map_err(internal)?{return Err(error(404,"Unknown user or team"))}
                    db.execute(
                        "INSERT OR REPLACE INTO grants VALUES(?,?,?)",
                        [target, project, detail],
                    )
                    .map_err(integrity)?;
                } else if db
                    .execute(
                        "DELETE FROM grants WHERE target=? AND project=?",
                        [target, project],
                    )
                    .map_err(integrity)?
                    == 0
                {
                    return Err(error(404, "Grant not found"));
                }
            }
            "promote" | "demote" | "disable" | "enable" => {
                let status: String = db
                    .query_row("SELECT status FROM users WHERE id=?", [target], |r| {
                        r.get(0)
                    })
                    .optional()
                    .map_err(internal)?
                    .ok_or_else(|| error(404, "Unknown account"))?;
                if matches!(action, "promote" | "demote") {
                    if status != "active" {
                        return Err(error(409, "Only active accounts can administer the hub"));
                    }
                    db.execute(
                        "UPDATE users SET admin=? WHERE id=?",
                        params![action == "promote", target],
                    )
                    .map_err(integrity)?;
                } else {
                    if (action == "enable") != (status == "disabled") {
                        return Err(error(409, "Account status changed"));
                    }
                    db.execute(
                        "UPDATE users SET status=?,admin=0 WHERE id=?",
                        [
                            if action == "disable" {
                                "disabled"
                            } else {
                                "invited"
                            },
                            target,
                        ],
                    )
                    .map_err(integrity)?;
                }
                if !db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE admin=1 AND status='active')",
                        [],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(internal)?
                {
                    return Err(error(409, "Keep at least one active administrator"));
                }
            }
            _ => return Err(error(400, "Unknown access action")),
        }
        self.audit(action, target, project, detail)
    }
}
