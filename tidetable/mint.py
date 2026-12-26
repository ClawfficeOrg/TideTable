"""tidetable mint-token: make a machine token for one project, in one command.

    tidetable mint-token chiton --scope read --scope write --days 90 \
        --server https://tidetable.compewtertutor.com --save

Against a hub (``--server``) the token is minted by the hub's admin endpoint
(``POST /api/admin/tokens``), which needs the hub's ``TK_API_TOKEN``: pass it
with ``--admin-token`` or set it in the environment. Without ``--server`` the
token is minted straight into the local tokens database (run that on the hub
host, e.g. ``docker exec tidetable-core tidetable mint-token ...``).

The token is printed once. ``--save`` also stores ``TIDETABLE_SERVER`` and
``TIDETABLE_TOKEN`` as user environment variables on Windows, so the secret never
has to be copied by hand.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sqlite3
from contextlib import closing
from pathlib import Path
import sys
import urllib.error
import urllib.request

from tidetable import access, tokens as tokens_store
from tidetable.jsonio import read_in_place
from tidetable.remote import warn_plain_http
from tidetable.serve import DEFAULT_REGISTRY

ALLOWED_SCOPES = ("read", "write", "*")
DEFAULT_DAYS = 90
ADMIN_PATH = "/api/admin/tokens"


def registry_slugs(registry: str) -> set[str]:
    """Slugs in the registry file, so a typo cannot mint a token for nothing."""
    data = read_in_place(registry)
    return {str(p["slug"]) for p in data.get("projects", []) if p.get("slug")}


def validate_request(body: object, known_slugs: set[str] | None) -> tuple[dict, str]:
    """Check a mint request. Returns (clean request, "") or ({}, reason).

    ``known_slugs`` None skips the registry check (used when the hub checks it).
    """
    if not isinstance(body, dict):
        return {}, "body must be a JSON object"
    slugs = body.get("slugs")
    if not isinstance(slugs, list) or not slugs or not all(isinstance(s, str) and s for s in slugs):
        return {}, "slugs must be a non-empty list of project slugs"
    scopes = body.get("scopes")
    if not isinstance(scopes, list) or not scopes:
        return {}, "scopes must be a non-empty list: read, write or *"
    bad = [s for s in scopes if s not in ALLOWED_SCOPES]
    if bad:
        return {}, f"unknown scope {bad[0]!r}; use read, write or *"
    days = body.get("days", DEFAULT_DAYS)
    if days is not None and (not isinstance(days, (int, float)) or isinstance(days, bool) or days <= 0):
        return {}, "days must be a positive number, or null for no expiry"
    if known_slugs is not None:
        unknown = [s for s in slugs if s not in known_slugs]
        if unknown:
            return {}, f"unknown project slug {unknown[0]!r}; add it to the registry first"
    return {"slugs": list(slugs), "scopes": list(scopes), "days": days}, ""


def mint_local(tokens_db: str, request: dict) -> str:
    """Mint into the local tokens database and return the token (shown once)."""
    if tokens_store.multi_user():
        raise SystemExit("Use the dashboard Credentials page in multi-user mode")
    tokens_store.init_db(tokens_db)
    return tokens_store.mint(tokens_db, request["slugs"], request["scopes"], request["days"])


def mint_remote(server: str, admin_token: str, request: dict) -> str:
    """Ask the hub's admin endpoint to mint; return the token it shows once."""
    url = server.rstrip("/") + ADMIN_PATH
    data = json.dumps(request).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        method="POST",
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {admin_token}"},
    )
    warn_plain_http(server, admin_token)
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace")
        raise SystemExit(f"hub refused the mint: HTTP {e.code} {detail}") from None
    except urllib.error.URLError as e:
        raise SystemExit(f"cannot reach {server}: {e.reason}") from None
    token = payload.get("token")
    if not token:
        raise SystemExit("hub answered without a token; see the hub log")
    return str(token)


def _set_user_env(pairs: list[tuple[str, str]]) -> None:
    """What ``setx`` does, without putting the token on a command line others can read."""
    import ctypes
    import winreg

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment", 0, winreg.KEY_SET_VALUE) as key:
        for name, value in pairs:
            winreg.SetValueEx(key, name, 0, winreg.REG_SZ, value)
    # Tell Explorer, so terminals opened from now on see the change. Best effort.
    broadcast, setting_change, abort_if_hung = 0xFFFF, 0x001A, 0x0002
    ctypes.windll.user32.SendMessageTimeoutW(
        broadcast, setting_change, 0, "Environment", abort_if_hung, 1000, None)


def save_user_env(server: str | None, token: str) -> list[str]:
    """Store the server and token as user environment variables. Returns what was set."""
    pairs = [("TIDETABLE_TOKEN", token)]
    if server:
        pairs.insert(0, ("TIDETABLE_SERVER", server))
    if sys.platform == "win32":
        _set_user_env(pairs)
        return [name for name, _ in pairs]
    # Elsewhere: print the lines to add to the shell profile instead of guessing one.
    for name, value in pairs:
        print(f'export {name}="{value}"')
    return []


def add_parser(sub) -> None:
    """Register ``tidetable mint-token`` on the top-level CLI."""
    p = sub.add_parser(
        "mint-token",
        help="Mint a machine token for one project (against a hub or locally)",
        description="Mint a per-project machine token. The token is shown once.",
    )
    p.add_argument("slug", help="Project slug from the registry, e.g. chiton")
    p.add_argument("--scope", action="append", dest="scopes", default=None,
                   help="read, write or * (repeatable; default: read and write)")
    p.add_argument("--days", type=float, default=DEFAULT_DAYS,
                   help=f"Expiry in days, 0 for no expiry (default: {DEFAULT_DAYS})")
    p.add_argument("--server", default=None,
                   help="Hub URL, e.g. https://tidetable.compewtertutor.com "
                        "(default: $TIDETABLE_SERVER; without one, mint locally)")
    p.add_argument("--admin-token", default=None,
                   help="The hub's TK_API_TOKEN (default: $TK_API_TOKEN, which "
                        "is safer: arguments show in process listings)")
    p.add_argument("--registry", default=DEFAULT_REGISTRY,
                   help="Local registry, used to check the slug (default: deploy/registry.json)")
    p.add_argument("--tokens-db", default=None,
                   help="Local tokens database (default: beside the registry, or $TK_TOKENS_DB)")
    p.add_argument("--save", action="store_true",
                   help="Also store TIDETABLE_SERVER and TIDETABLE_TOKEN as user env vars")
    p.set_defaults(func=run)


def run(args: argparse.Namespace) -> int:
    """Mint the token, print it once, and optionally save it to the user environment."""
    scopes = args.scopes or ["read", "write"]
    days = None if args.days == 0 else args.days
    server = args.server or os.environ.get("TIDETABLE_SERVER", "").strip() or None
    if args.save and not server:
        raise SystemExit("--save needs a hub: pass --server or set TIDETABLE_SERVER")

    if server:
        # The hub checks the slug itself, so a local registry is not needed.
        request, reason = validate_request(
            {"slugs": [args.slug], "scopes": scopes, "days": days}, None)
        if reason:
            raise SystemExit(reason)
        admin = args.admin_token or os.environ.get("TK_API_TOKEN", "").strip()
        if not admin:
            raise SystemExit("set TK_API_TOKEN (the hub's admin token) or pass --admin-token")
        token = mint_remote(server, admin, request)
    else:
        request, reason = validate_request(
            {"slugs": [args.slug], "scopes": scopes, "days": days},
            registry_slugs(args.registry))
        if reason:
            raise SystemExit(reason)
        tokens_db = tokens_store.tokens_db_for_registry(args.registry, args.tokens_db)
        token = mint_local(tokens_db, request)

    expiry = "no expiry" if days is None else f"expires in {days:g} days"
    print(f"token for {args.slug} ({', '.join(scopes)}; {expiry}):")
    print(token)
    print("Shown once. Copy it now, or rerun with --save.")
    if args.save:
        saved = save_user_env(server, token)
        if saved:
            print(f"saved user env vars: {', '.join(saved)} (open a new terminal to see them)")
    return 0


def manage(registry: str, tokens_db: str, actor: str, body: dict, request_id: str) -> dict:
    """Handle a signed-in dashboard user's request. Never trust a caller-supplied actor."""
    if not isinstance(body, dict):
        raise access.AccessError(400, "Expected a credential request")
    projects = registry_slugs(registry)
    tokens_store.init_db(tokens_db)
    path = access.database(registry)
    with closing(access._connect(path)) as db, db:
        # Keep revocation, replacement and the audit entry in one SQLite transaction.
        if Path(tokens_db).resolve() != path.resolve():
            db.execute("ATTACH DATABASE ? AS credentials", (tokens_db,))
        db.execute("BEGIN IMMEDIATE")
        user = access._active(db, actor)
        if not user or user["status"] != "active":
            raise access.AccessError(403, "Active membership required")
        admin = bool(user["admin"])
        action = body.get("action")
        if action == "list":
            return _inventory(db, actor, admin, projects)
        if db.execute("SELECT 1 FROM audit WHERE request_id=?", (request_id,)).fetchone():
            raise access.AccessError(409, "Request already applied")
        if action == "grant-agent":
            if not admin:
                raise access.AccessError(403, "Administrator access required")
            name, project = body.get("name"), body.get("project")
            if (not isinstance(name, str) or not re.fullmatch("[a-z0-9][a-z0-9_-]{0,47}", name)
                    or not isinstance(project, str) or project not in projects):
                raise access.AccessError(400, "Invalid service agent or project")
            target = "agent:" + name
            db.execute("INSERT OR IGNORE INTO agents VALUES (?)", (target,))
            db.execute("INSERT OR IGNORE INTO grants VALUES (?,?,'Agent')", (target, project))
            access._audit(db, actor, action, target, project, "Agent", request_id)
            return {"ok": True}
        if action not in ("issue", "rotate", "revoke"):
            raise access.AccessError(400, "Unknown credential action")
        prefix = body.get("prefix")
        if action == "issue":
            target = body.get("principal", actor)
            slugs, scopes = body.get("slugs"), body.get("scopes")
        else:
            if not isinstance(prefix, str) or not re.fullmatch("[a-f0-9]{8}", prefix):
                raise access.AccessError(400, "Provide the public prefix only")
            row = db.execute("SELECT * FROM machine_tokens WHERE prefix=? AND revoked=0",
                             (prefix,)).fetchone()
            if not row or (row["principal"] != actor and not admin):
                raise access.AccessError(404, "Active credential not found")
            target = row["principal"]
            slugs, scopes = json.loads(row["slugs"]), json.loads(row["scopes"])
            db.execute("UPDATE machine_tokens SET revoked=1 WHERE prefix=?", (prefix,))
            if action == "revoke":
                access._audit(db, actor, action, target or "legacy", ",".join(slugs), prefix, request_id)
                return {"ok": True}
        if target != actor and not (admin and isinstance(target, str) and target.startswith("agent:")):
            raise access.AccessError(403, "Only the owner can issue or rotate a personal credential")
        days = body.get("days", DEFAULT_DAYS)
        if (type(days) is not int or not 1 <= days <= 365 or not isinstance(slugs, list)
                or not slugs or not all(isinstance(s, str) and s in projects for s in slugs)
                or not isinstance(scopes, list) or not scopes
                or not all(s in ("read", "write") for s in scopes)):
            raise access.AccessError(400, "Choose registered projects, read/write scopes and 1–365 days")
        roles = access.current_roles(db, target)
        if any(s not in roles or ("write" in scopes and not access.can_write(roles[s])) for s in slugs):
            raise access.AccessError(403, "Credential exceeds current project permissions")
        new, secret, _ = tokens_store.issue(db, slugs, scopes, days, target)
        detail = f"{new} {','.join(scopes)} {days}d"
        if action == "rotate":
            detail = f"{prefix} → {detail}"
        access._audit(db, actor, action, target, ",".join(slugs), detail, request_id)
        return {"prefix": new, "token": secret}


def _inventory(db: sqlite3.Connection, actor: str, admin: bool, projects: set[str]) -> dict:
    """Only public identifiers leave the database on list requests."""
    principals = [actor]
    if admin:
        principals.extend(r[0] for r in db.execute("SELECT id FROM agents ORDER BY id"))
    grants = {p: access.current_roles(db, p) for p in principals}
    rows = db.execute("""SELECT principal,prefix,slugs,scopes,expires_at FROM machine_tokens
                         WHERE revoked=0 AND (principal=? OR ?) ORDER BY created_at DESC""",
                      (actor, admin))
    return {
        "actor": actor, "admin": admin, "projects": sorted(projects) if admin else [],
        "grants": {p: {s: access.can_write(r) for s, r in roles.items() if s in projects}
                   for p, roles in grants.items()},
        "credentials": [dict(r, slugs=json.loads(r["slugs"]), scopes=json.loads(r["scopes"]))
                        for r in rows],
    }
