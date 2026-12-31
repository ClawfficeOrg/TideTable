"""Persistent dashboard memberships. Every grant change and its audit share a transaction."""
from __future__ import annotations

import json
import os
import re
import sqlite3
from contextlib import closing
from pathlib import Path

from tidetable.cli import utc_now

ROLES = ("Viewer", "Developer", "Maintainer")

# Exact templates keep a new endpoint closed until its permission is chosen.
GRANTS = {
    "read": frozenset((*ROLES, "Agent")),
    "work": frozenset(("Developer", "Maintainer", "Agent")),
    "review": frozenset(("Developer", "Maintainer")),
    "manage": frozenset(("Maintainer",)),
    "personal": frozenset(ROLES),
    "admin": frozenset(("Admin",)),
}
ROUTE_POLICY = {
    ("GET", "/api/projects"): "read",
    ("GET", "/api/stream"): "read",
    **{("GET", "/api/{slug}/" + verb): "read" for verb in (
        "ready", "next", "list", "deps", "history", "look-queue", "validate",
        "parallel", "sessions", "sidebar", "base", "conflicts")},
    **{("POST", "/api/{slug}/" + verb): "work" for verb in (
        "start", "done", "reset", "look-defer", "heartbeat")},
    ("POST", "/api/{slug}/look-clear"): "review",
    **{("POST", "/api/{slug}/" + verb): "manage" for verb in (
        "status", "add", "add-phase", "move", "edit")},
    ("POST", "/api/credentials"): "personal",
    ("GET", "/api/admin/access"): "admin",
    ("POST", "/api/admin/access"): "admin",
    ("POST", "/api/admin/projects"): "admin",
    ("POST", "/api/admin/tokens"): "admin",
}


def permits(method: str, route: str, roles: list[str], *, force: bool = False) -> bool:
    group = ROUTE_POLICY.get((method, route))
    return bool(group and GRANTS[group].intersection(roles)
                and (not force or GRANTS["manage"].intersection(roles)))


_SCHEMA = """
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, status TEXT NOT NULL, admin INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS agents (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS teams (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS members (
    team TEXT REFERENCES teams(id) ON DELETE CASCADE, user TEXT REFERENCES users(id),
    PRIMARY KEY(team,user));
CREATE TABLE IF NOT EXISTS grants (
    target TEXT, project TEXT, role TEXT NOT NULL, PRIMARY KEY(target,project));
CREATE TABLE IF NOT EXISTS audit (
    seq INTEGER PRIMARY KEY, at TEXT, actor TEXT, action TEXT, target TEXT,
    project TEXT, detail TEXT, request_id TEXT UNIQUE);
CREATE TABLE IF NOT EXISTS migrations (name TEXT PRIMARY KEY);
"""


class AccessError(Exception):
    def __init__(self, status: int, message: str) -> None:
        self.status = status
        super().__init__(message)


def database(registry: str) -> Path:
    return Path(registry).with_name("access.sqlite")


def _connect(path: Path) -> sqlite3.Connection:
    db = sqlite3.connect(path)
    db.row_factory = sqlite3.Row
    try:
        db.execute("PRAGMA foreign_keys=ON")
        db.executescript(_SCHEMA)
        if not db.execute("SELECT 1 FROM migrations WHERE name='readers'").fetchone():
            with db:
                db.execute("BEGIN IMMEDIATE")
                if db.execute("INSERT OR IGNORE INTO migrations VALUES ('readers')").rowcount:
                    _import_readers(db)
        return db
    except Exception:
        db.close()
        raise


def _import_readers(db: sqlite3.Connection) -> None:
    # Never reapply a revoked Viewer grant when the hub restarts.
    readers = json.loads(os.getenv("TK_DASHBOARD_READERS") or "{}")
    if not isinstance(readers, dict):
        raise ValueError("invalid dashboard reader map")
    for uid, projects in readers.items():
        if not re.fullmatch("[a-f0-9]{64}", uid) or not isinstance(projects, list):
            raise ValueError("invalid dashboard reader")
        db.execute("INSERT INTO users VALUES (?,?,'active',0)", (uid, uid[:12]))
        for project in set(projects):
            if not isinstance(project, str) or not project:
                raise ValueError("invalid dashboard project")
            db.execute("INSERT INTO grants VALUES (?,?,'Viewer')", (uid, project))
            _audit(db, "migration", "import", uid, project, "Viewer", None)


def _audit(db: sqlite3.Connection, actor: str, action: str, target: str,
           project: str, detail: str, request_id: str | None) -> None:
    db.execute("""INSERT INTO audit(at,actor,action,target,project,detail,request_id)
                  VALUES (?,?,?,?,?,?,?)""",
               (utc_now(), actor, action, target, project, detail, request_id))


def _user(db: sqlite3.Connection, uid: str) -> sqlite3.Row | None:
    return db.execute("SELECT * FROM users WHERE id=?", (uid,)).fetchone()


def _active(db: sqlite3.Connection, uid: str) -> sqlite3.Row | None:
    user = _user(db, uid)
    if user and user["status"] == "disabled":
        raise AccessError(401, "Account disabled")
    return user


def roles(path: Path, uid: str) -> dict[str, list[str]]:
    with closing(_connect(path)) as db:
        db.execute("BEGIN")
        return current_roles(db, uid)


def can_write(roles: list[str]) -> bool:
    return bool(GRANTS["work"].intersection(roles))


def current_roles(db: sqlite3.Connection, uid: str) -> dict[str, list[str]]:
    if uid.startswith("agent:"):
        return {r[0]: ["Agent"] for r in db.execute(
            "SELECT project FROM grants WHERE target=? AND role='Agent'", (uid,))}
    user = _active(db, uid)
    if not user or user["status"] != "active":
        return {}
    result: dict[str, list[str]] = {}
    for project, role in db.execute("""
            SELECT DISTINCT project,role FROM grants
            WHERE target=? OR target IN (SELECT team FROM members WHERE user=?)
            ORDER BY project,role""", (uid, uid)):
        if role in ROLES:
            result.setdefault(project, []).append(role)
    return result


def _bootstrap(db: sqlite3.Connection, actor: str) -> bool:
    return (actor == os.getenv("TK_BOOTSTRAP_ADMIN")
            and not db.execute("SELECT 1 FROM users WHERE admin=1").fetchone())


def _admin(db: sqlite3.Connection, actor: str) -> None:
    user = _active(db, actor)
    if not user or not user["admin"] or user["status"] != "active":
        raise AccessError(403, "Administrator access required")


def overview(path: Path, actor: str, projects: list[str]) -> dict:
    with closing(_connect(path)) as db:
        db.execute("BEGIN")
        user = _active(db, actor)
        if _bootstrap(db, actor):
            return {"mode": "bootstrap"}
        if user and user["status"] == "invited":
            return {"mode": "accept"}
        _admin(db, actor)
        return {
            "mode": "admin", "actor": actor, "projects": projects, "roles": ROLES,
            "users": [dict(r) for r in db.execute("SELECT * FROM users ORDER BY name,id")],
            "teams": [r[0] for r in db.execute("SELECT id FROM teams ORDER BY id")],
            "members": [dict(r) for r in db.execute("SELECT * FROM members ORDER BY team,user")],
            "grants": [dict(r) for r in db.execute("SELECT * FROM grants ORDER BY project,target")],
            "audit": [dict(r) for r in db.execute("""
                SELECT at,actor,action,target,project,detail FROM audit ORDER BY seq DESC LIMIT 50""")]
        }


def change(path: Path, actor: str, body: dict, projects: list[str], request_id: str) -> None:
    """Serialize eligibility, mutation, last-admin guard and replay protection."""
    with closing(_connect(path)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        user = _active(db, actor)
        if not isinstance(body, dict) or any(not isinstance(v, str) for v in body.values()):
            raise AccessError(400, "Expected a JSON object with string fields")
        if db.execute("SELECT 1 FROM audit WHERE request_id=?", (request_id,)).fetchone():
            raise AccessError(409, "Request already applied")
        action = body.get("action", "")
        if action == "bootstrap" and _bootstrap(db, actor):
            name = body.get("name", "").strip()
            if not 1 <= len(name) <= 80:
                raise AccessError(400, "Enter a name of up to 80 characters")
            db.execute("""INSERT INTO users VALUES (?,?,'active',1)
                          ON CONFLICT(id) DO UPDATE SET name=excluded.name,admin=1""", (actor, name))
            _audit(db, actor, action, actor, "", name, request_id)
            return
        if action == "accept" and user and user["status"] == "invited":
            db.execute("UPDATE users SET status='active' WHERE id=?", (actor,))
            _audit(db, actor, action, actor, "", "", request_id)
            return
        _admin(db, actor)
        target = body.get("target", "")
        project = ""
        detail = ""
        try:
            if action == "invite":
                detail = body.get("name", "").strip()
                if not re.fullmatch("[a-f0-9]{64}", target) or not 1 <= len(detail) <= 80:
                    raise AccessError(400, "Enter a valid account ID and a name of up to 80 characters")
                db.execute("INSERT INTO users VALUES (?,?,'invited',0)", (target, detail))
            elif action == "create-team":
                if not re.fullmatch("[A-Za-z0-9][A-Za-z0-9 ._-]{0,47}", target):
                    raise AccessError(400, "Use a team name of 1–48 letters, numbers, spaces, dots, _ or -")
                db.execute("INSERT INTO teams VALUES (?)", (target,))
            elif action == "delete-team":
                if not db.execute("DELETE FROM teams WHERE id=?", (target,)).rowcount:
                    raise AccessError(404, "Unknown team")
                db.execute("DELETE FROM grants WHERE target=?", (target,))
            elif action in ("join", "leave"):
                detail = body.get("team", "")
                if action == "join":
                    db.execute("INSERT INTO members VALUES (?,?)", (detail, target))
                elif not db.execute("DELETE FROM members WHERE team=? AND user=?",
                                    (detail, target)).rowcount:
                    raise AccessError(404, "Membership not found")
            elif action in ("grant", "revoke"):
                project = body.get("project", "")
                if action == "grant":
                    detail = body.get("role", "")
                    if detail not in ROLES or project not in projects:
                        raise AccessError(400, "Unknown project or role")
                    if not (_user(db, target) or db.execute(
                            "SELECT 1 FROM teams WHERE id=?", (target,)).fetchone()):
                        raise AccessError(404, "Unknown user or team")
                    db.execute("INSERT OR REPLACE INTO grants VALUES (?,?,?)", (target, project, detail))
                elif not db.execute("DELETE FROM grants WHERE target=? AND project=?",
                                    (target, project)).rowcount:
                    raise AccessError(404, "Grant not found")
            elif action in ("promote", "demote", "disable", "enable"):
                subject = _user(db, target)
                if not subject:
                    raise AccessError(404, "Unknown account")
                if action in ("promote", "demote"):
                    if subject["status"] != "active":
                        raise AccessError(409, "Only active accounts can administer the hub")
                    db.execute("UPDATE users SET admin=? WHERE id=?", (action == "promote", target))
                else:
                    if (action == "enable") != (subject["status"] == "disabled"):
                        raise AccessError(409, "Account status changed")
                    # Re-enabling requires fresh acceptance and never restores admin rights.
                    status = "disabled" if action == "disable" else "invited"
                    db.execute("UPDATE users SET status=?,admin=0 WHERE id=?", (status, target))
                if not db.execute("SELECT 1 FROM users WHERE admin=1 AND status='active'").fetchone():
                    raise AccessError(409, "Keep at least one active administrator")
            else:
                raise AccessError(400, "Unknown access action")
        except sqlite3.IntegrityError as exc:
            raise AccessError(409, "Already exists or references a missing user or team") from exc
        _audit(db, actor, action, target, project, detail, request_id)
