"""tidetable.serve — single-writer core API over tidetable.cli.

Single-writer rule: all DAG reads and writes delegate to tidetable.cli
functions (ready_tasks, find_next, set_status, FileLock + write_json, ...).
This module implements no scheduling, claim, or lock logic of its own —
it only maps HTTP routes to cli entry points and enforces the bearer check.
"""
from __future__ import annotations

import argparse
import hmac
import json
import os
import socket
import sys
import threading
import time
import traceback
from collections.abc import Mapping
from http.server import BaseHTTPRequestHandler, HTTPServer, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, quote, unquote, urlsplit

from tidetable import access, cli
from tidetable.auth import DashboardIdentity, verify_dashboard
from tidetable import sessions as sessions_store
from tidetable import tokens as tokens_store
from tidetable import jsonio
from tidetable.jsonio import FileLock, LockTimeout, WriteFailed

#: Serializes write handlers in-process; the FileLock serializes across processes.
#: Both are held for the whole reload-mutate-write cycle.
_WRITE_LOCK = threading.Lock()

#: (method, path template) -> tidetable.cli handler name.
#: GET reads return current --json shapes; POST writes go through the same
#: locked reload-mutate-write path as the CLI. Presence lives in
#: tidetable.sessions (1.1.3); per-project machine tokens in
#: tidetable.tokens (1.4.1).
#: most bytes read from an unauthenticated request body before answering 401/403.
_UNAUTH_DRAIN_LIMIT = 64 * 1024

#: Largest POST body the hub accepts; the biggest real ones are a task's text fields.
_MAX_BODY = 1024 * 1024
#: How much of an oversized body is read and thrown away so its sender sees the 413.
_OVERSIZE_DRAIN_LIMIT = 16 * 1024 * 1024

# These endpoints require separate authentication before project routing.
ADMIN_ROUTES = {
    ("POST", "/api/credentials"): "_admin_access",
    ("GET", "/api/admin/access"): "_admin_access",
    ("POST", "/api/admin/access"): "_admin_access",
    ("POST", "/api/admin/projects"): "_admin_register_project",
    ("POST", "/api/admin/tokens"): "_admin_mint_token",
}

ROUTES: dict[tuple[str, str], str] = {
    ("GET", "/api/projects"): "cmd_list",
    ("GET", "/api/{slug}/ready"): "cmd_ready",
    ("GET", "/api/{slug}/next"): "cmd_next",
    ("GET", "/api/{slug}/list"): "cmd_list",
    ("GET", "/api/{slug}/deps"): "cmd_deps",
    ("GET", "/api/{slug}/history"): "cmd_history",
    ("GET", "/api/{slug}/look-queue"): "cmd_look_queue",
    ("GET", "/api/{slug}/validate"): "cmd_validate",
    ("GET", "/api/{slug}/parallel"): "cmd_parallel",
    ("GET", "/api/{slug}/sessions"): "sessions",
    ("GET", "/api/{slug}/sidebar"): "sidebar",
    ("GET", "/api/{slug}/base"): "base",
    ("GET", "/api/{slug}/conflicts"): "cmd_conflicts",
    ("GET", "/api/stream"): "stream",
    ("POST", "/api/{slug}/start"): "cmd_start",
    ("POST", "/api/{slug}/done"): "cmd_done",
    ("POST", "/api/{slug}/reset"): "cmd_reset",
    ("POST", "/api/{slug}/status"): "cmd_status",
    ("POST", "/api/{slug}/add"): "cmd_add",
    ("POST", "/api/{slug}/add-phase"): "cmd_add_phase",
    ("POST", "/api/{slug}/move"): "cmd_move",
    ("POST", "/api/{slug}/edit"): "cmd_edit",
    ("POST", "/api/{slug}/look-defer"): "cmd_look_defer",
    ("POST", "/api/{slug}/look-clear"): "cmd_look_clear",
    ("POST", "/api/{slug}/heartbeat"): "heartbeat",
}

DEFAULT_BIND = "127.0.0.1"
DEFAULT_PORT = 8471
DEFAULT_REGISTRY = "deploy/registry.json"


def _extract_presented(headers: Mapping[str, str]) -> str:
    """The Bearer secret from an Authorization header, or "" when absent."""
    auth = headers.get("Authorization", headers.get("authorization", ""))
    scheme, _, provided = auth.partition(" ")
    if scheme.lower() != "bearer" or not provided:
        return ""
    return provided.strip()


def check_bearer(headers: Mapping[str, str], tokens_db: str | None = None,
                 registry: str = DEFAULT_REGISTRY) -> bool:
    """Only explicit legacy mode allows the shared bearer on ordinary routes."""
    presented = _extract_presented(headers)
    if presented and tokens_db and tokens_store.resolve(
            tokens_db, presented, access.database(registry)) is not None:
        return True
    expected = os.environ.get("TK_API_TOKEN", "")
    return bool(not tokens_store.multi_user() and expected and presented
                and _same_secret(presented, expected))


def _same_secret(presented: str, expected: str) -> bool:
    """Constant-time compare. As bytes: compare_digest raises on a non-ASCII str."""
    return hmac.compare_digest(presented.encode("utf-8", "replace"), expected.encode("utf-8", "replace"))


def tokens_db_for_registry(registry: str = DEFAULT_REGISTRY,
                           explicit: str | None = None) -> str:
    """Where machine tokens live: explicit flag, else $TK_TOKENS_DB, else beside the registry."""
    return tokens_store.tokens_db_for_registry(registry, explicit)


def _resolve_tokens_db(registry: str,
                       tokens_db: str | None = None) -> str:
    return tokens_db_for_registry(registry, tokens_db)


def _credential(headers: Mapping[str, str], registry: str,
                tokens_db: str | None) -> tokens_store.Credential | None:
    return tokens_store.resolve(_resolve_tokens_db(registry, tokens_db),
                                _extract_presented(headers), access.database(registry))


def bearer_auth(headers: Mapping[str, str], slug: str | None = None,
                scope: str | None = None, registry: str = DEFAULT_REGISTRY,
                tokens_db: str | None = None) -> tuple[bool, bool]:
    """Return (authorized, forbidden) to distinguish a missing identity from a missing grant."""
    credential = _credential(headers, registry, tokens_db)
    if credential is None:
        return check_bearer(headers), False
    ok = credential.permits(slug, scope)
    return ok, not ok


def allowed_slugs(headers: Mapping[str, str], registry: str = DEFAULT_REGISTRY,
                  tokens_db: str | None = None) -> list[str] | None:
    """Only the authenticated legacy shared token gets unrestricted discovery."""
    token = _credential(headers, registry, tokens_db)
    if token is None:
        return None if check_bearer(headers) else []
    return token.slugs if token.permits(None, "read") else []


def stream_scope(headers: Mapping[str, str], wanted: list[str] | None,
                 registry: str = DEFAULT_REGISTRY,
                 tokens_db: str | None = None) -> tuple[list[str] | None, bool]:
    """Limit both replay and live events to currently readable projects."""
    visible = allowed_slugs(headers, registry, tokens_db)
    if visible is None:
        return wanted, False
    if not visible or (wanted and not set(wanted).issubset(visible)):
        return None, True
    return wanted or visible, False


def build_parser() -> argparse.ArgumentParser:
    """Argument parser for `tidetable serve`."""
    parser = argparse.ArgumentParser(
        prog="tidetable serve",
        description="Serve the single-writer core API (scaffold delegating to cli)",
    )
    parser.add_argument("--port", type=int, default=DEFAULT_PORT,
                        help=f"Port to bind (default: {DEFAULT_PORT})")
    parser.add_argument("--bind", default=DEFAULT_BIND,
                        help=f"Address to bind (default: {DEFAULT_BIND})")
    parser.add_argument("--registry", default=DEFAULT_REGISTRY,
                        help=f"Registry JSON path (default: {DEFAULT_REGISTRY})")
    parser.add_argument("--sessions-db", default=None,
                        help="Sessions sqlite path (default: sessions.db beside "
                             "the registry, or $TK_SESSIONS_DB)")
    parser.add_argument("--tokens-db", default=None,
                        help="Machine-tokens sqlite path (default: tokens.db beside "
                             "the registry, or $TK_TOKENS_DB)")
    return parser


def load_registry(registry: str = DEFAULT_REGISTRY) -> dict:
    """Read the registry file (slug, repo_url, todo_path per project)."""
    data = jsonio.read_in_place(registry)
    if not isinstance(data, dict):
        return {"projects": []}
    return data


def todo_path_for_slug(slug: str, registry: str = DEFAULT_REGISTRY) -> str | None:
    """Resolve a registry slug to its todo file path. None when unknown.

    todo_path entries are relative to the repo root, so probe the sensible
    bases in order: cwd, the registry file's grandparent (deploy/ -> root),
    then the registry's own directory. First existing file wins; otherwise
    the cwd-joined path so the caller surfaces a normal file-not-found.
    """
    data = load_registry(registry)
    projects = data.get("projects", [])
    entry = next((p for p in projects if p.get("slug") == slug), None)
    if entry is None:
        return None
    raw = str(entry.get("todo_path", ""))
    if not raw:
        return None
    if Path(raw).is_absolute():
        return raw
    candidates = [
        Path.cwd() / raw,
        Path(registry).parent.parent / raw,
        Path(registry).parent / raw,
    ]
    for candidate in candidates:
        if candidate.is_file():
            return str(candidate)
    return str(candidates[0])


def sessions_db_for_registry(registry: str = DEFAULT_REGISTRY,
                             explicit: str | None = None) -> str:
    """Where presence lives: explicit flag, else $TK_SESSIONS_DB, else beside the registry.

    Beside-the-registry keeps /srv layouts working with no extra flags: point
    --registry at /srv/.../registry.json and sessions.db lands next to it.
    """
    if explicit:
        return explicit
    env = os.environ.get("TK_SESSIONS_DB", "").strip()
    if env:
        return env
    return str(Path(registry).parent / "sessions.db")


def _resolve_sessions_db(registry: str,
                         sessions_db: str | None = None) -> str:
    return sessions_db_for_registry(registry, sessions_db)


def _text(value: object) -> str | None:
    """A body field as text, or None when absent — None keeps the stored value."""
    if value is None:
        return None
    text = str(value).strip()
    return text or None


def _note_heartbeat(sessions_db: str, agent_id: str, slug: str,
                    body: Mapping[str, object], task_id: str | None,
                    lease_expires_at: str | None = None) -> None:
    """Best-effort presence write. Never raises — losing a heartbeat must not
    fail the todo write it rides along with (same rule as the event log)."""
    try:
        sessions_store.upsert_heartbeat(
            sessions_db, agent_id, slug, task_id,
            repo=_text(body.get("repo")),
            branch=_text(body.get("branch")),
            worktree=_text(body.get("worktree")),
            host=_text(body.get("host")) or socket.gethostname(),
            model=_text(body.get("model")),
            detail=_text(body.get("detail")),
            lease_expires_at=lease_expires_at,
        )
    except Exception:
        pass


def _note_release(sessions_db: str, agent_id: str, slug: str, task_id: str | None = None) -> None:
    """Best-effort task clear after done/reset. Never raises."""
    try:
        sessions_store.clear_task(sessions_db, agent_id, slug, task_id)
    except Exception:
        pass


def match_route(method: str, path: str) -> tuple[str | None, str | None]:
    """Match (method, path) against ROUTES. Returns (template, slug)."""
    if (method, path) in ROUTES:
        return path, None
    for (route_method, template) in ROUTES:
        if route_method != method:
            continue
        if "{slug}" not in template:
            continue
        prefix, _, suffix = template.partition("{slug}")
        if not path.startswith(prefix) or not path.endswith(suffix):
            continue
        slug = path[len(prefix):len(path) - len(suffix) if suffix else None]
        if slug and "/" not in slug:
            return template, slug
    return None, None


def _truthy(value: str | None) -> bool:
    return str(value or "").strip().lower() in ("1", "true", "yes", "on")


#: Live poll cadence for /api/stream (spec: 1-2s). Heartbeat comment keeps
#: proxies/EventSource alive; Traefik must run with buffering off for this route.
SSE_POLL_INTERVAL = 1.0
SSE_HEARTBEAT_INTERVAL = 15.0


#: Where a stream reader is: slug -> byte position in that project's event log. As text
#: (``id:``, ``Last-Event-ID``, ``?since=``) it is ``slug:position,...``. A position belongs
#: to one append-only log, so other projects, the subscription and equal timestamps cannot
#: shift it; a single number over the merged list was shifted by all three.
Cursor = dict[str, int]


def parse_cursor(raw: str) -> Cursor:
    """Text to cursor. Anything unreadable, or an old numeric id, starts from the beginning:
    a repeated event is harmless, a skipped one is not."""
    cursor: Cursor = {}
    for part in raw.split(","):
        slug, sep, position = part.strip().rpartition(":")
        if sep and slug and position.isascii() and position.isdigit() and len(position) < 19:
            cursor[unquote(slug)] = int(position)
    return cursor


def format_cursor(cursor: Cursor) -> str:
    return ",".join(f"{quote(slug, safe='')}:{position}" for slug, position in sorted(cursor.items()))


def parse_stream_params(query: Mapping[str, str],
                        headers: Mapping[str, str] | None = None) -> tuple[list[str] | None, Cursor]:
    """Parse ``?slugs=a,b&since=ID`` plus ``Last-Event-ID`` fallback.

    Returns (slugs or None for all, cursor). ``since`` is the ``id`` of the last
    event seen. The query param wins; otherwise the ``Last-Event-ID`` request
    header (reconnects from EventSource) is honored.
    """
    raw_slugs = (query.get("slugs") or query.get("slug") or "").strip()
    slugs: list[str] | None = None
    if raw_slugs:
        slugs = [s.strip() for s in raw_slugs.split(",") if s.strip()] or None
    since_raw = (query.get("since") or "").strip()
    if not since_raw and headers is not None:
        since_raw = str(headers.get("Last-Event-ID",
                                    headers.get("last-event-id", "")) or "").strip()
    return slugs, parse_cursor(since_raw)


def resolve_stream_slugs(wanted: list[str] | None,
                         registry: str = DEFAULT_REGISTRY) -> list[str]:
    """Slugs to stream: the requested subset, or every registry slug."""
    data = load_registry(registry)
    known = [str(p.get("slug", "")) for p in data.get("projects", []) if p.get("slug")]
    if wanted is None:
        return known
    keep = set(wanted)
    return [s for s in known if s in keep]


def stream_events_since(slugs: list[str] | None, cursor: Cursor,
                        registry: str = DEFAULT_REGISTRY) -> tuple[list[tuple[dict, str]], Cursor]:
    """Events after ``cursor``: ([(event, id)], the cursor to continue from).

    Reads the same ``*.events.jsonl`` the projector ingests (1.2.1), so replay
    works with no DB, and only the bytes past the cursor. Projects are merged by
    ``at``, but one project's events always stay in log order: each id says how
    far every log was read, so going out of order would skip events on a reconnect.
    """
    current = {s: cursor.get(s, 0) for s in resolve_stream_slugs(slugs, registry)}
    found: list[tuple[str, str, dict, int]] = []
    ends: Cursor = {}
    for slug, position in current.items():
        todo_path = todo_path_for_slug(slug, registry)
        if todo_path is None:
            continue
        log = jsonio.events_path(todo_path)
        try:
            if log.stat().st_size == position:
                continue
            # A hub write appends its event first and takes it back if the save fails. Under
            # the write lock the log holds only events that stay.
            with _WRITE_LOCK:
                size = log.stat().st_size
            events, ends[slug] = jsonio.read_events_from(todo_path, position, size)
        except OSError:
            continue
        latest = ""
        for event, end in events:
            latest = max(latest, str(event.get("at", "")))
            found.append((latest, slug, {**event, "slug": slug}, end))
    found.sort(key=lambda item: item[0])          # stable: log order holds within a slug
    out: list[tuple[dict, str]] = []
    for _, slug, event, end in found:
        current[slug] = end
        out.append((event, format_cursor(current)))
    current.update(ends)
    return out, current


def format_sse(payload: dict, event_id: str | None = None,
               event: str | None = None) -> str:
    """One SSE frame: optional ``event:``/``id:`` lines plus ``data: {json}``."""
    lines: list[str] = []
    if event:
        lines.append(f"event: {event}")
    if event_id is not None:
        lines.append(f"id: {event_id}")
    lines.append(f"data: {json.dumps(payload, ensure_ascii=False, sort_keys=True)}")
    return "\n".join(lines) + "\n\n"


def handle_get(route: str, slug: str | None, query: Mapping[str, str],
               registry: str = DEFAULT_REGISTRY,
               sessions_db: str | None = None,
               visible_slugs: list[str] | None = None) -> tuple[int, dict]:
    """Serve one GET read by delegating to tidetable.cli — no DAG logic here.

    Returns (status, payload) where payload matches the CLI --json shape for
    the same read. Raises FileNotFoundError for a missing registry/todo file.
    ``visible_slugs`` (a scoped machine token's slugs; None means all) filters
    the project list so it never names a project the caller cannot open.
    """
    if route == "/api/projects":
        data = load_registry(registry)
        projects = data.get("projects", [])
        if visible_slugs is not None:
            projects = [p for p in projects if p.get("slug") in visible_slugs]
        return 200, {"projects": projects}

    if slug is None:
        return 400, {"error": "missing slug"}
    todo_path = todo_path_for_slug(slug, registry)
    if todo_path is None:
        return 404, {"error": f"unknown slug: {slug}"}
    data = cli.load_todo(todo_path)

    if route == "/api/{slug}/ready":
        tiers = cli.resolved_tiers(data, todo_path)
        ready = cli.ready_tasks(data)
        running = cli.in_progress_tasks(data)
        # in_progress tasks hold their paths: same greedy ID-order split as cmd_ready.
        selected, deferred = cli.disjoint_tasks(ready, running)
        conflicts = cli.touch_conflicts(ready + running)
        listed = selected if _truthy(query.get("disjoint")) else ready
        return 200, {
            "ready": [cli.task_summary(t, tiers) for t in listed],
            "disjoint": _truthy(query.get("disjoint")),
            "deferred": [
                {"id": d["task"]["id"], "title": d["task"].get("title", ""),
                 "conflicts_with": d["conflicts_with"]}
                for d in deferred
            ],
            "conflicts": conflicts,
            "in_progress": [cli.task_summary(t, tiers) for t in running],
            "blocked": cli.blocked_report(data),
        }

    if route == "/api/{slug}/next":
        tiers = cli.resolved_tiers(data, todo_path)
        owner = query.get("owner") or cli.default_owner()
        resume_raw = query.get("resume", "1").strip().lower()
        resume = resume_raw not in ("0", "false", "no", "off")
        task = cli.find_next(
            data,
            resume=resume,
            owner=owner,
            disjoint=_truthy(query.get("disjoint")),
        )
        if task is None:
            return 404, {"task": None, "blocked": cli.blocked_report(data)}
        return 200, {
            "task": cli.task_summary(task, tiers),
            "resumed": task.get("status") == "in_progress",
        }

    if route == "/api/{slug}/list":
        return 200, cli.list_payload(data)

    if route == "/api/{slug}/deps":
        task_id = (query.get("task") or query.get("task_id") or "").strip()
        if not task_id:
            return 400, {"error": "missing ?task=<id>"}
        payload = cli.deps_payload(data, task_id)
        if payload is None:
            return 404, {"error": f"task {task_id} not found"}
        return 200, payload

    if route == "/api/{slug}/history":
        events = cli.read_events(todo_path)
        task_id = (query.get("task") or "").strip()
        if task_id:
            events = [e for e in events if e.get("task") == task_id]
        limit_raw = (query.get("limit") or "").strip()
        try:
            limit = int(limit_raw) if limit_raw else 50
        except ValueError:
            limit = 50
        if limit and limit > 0:
            events = events[-limit:]
        return 200, {"path": str(cli.events_path(todo_path)), "events": events}

    if route == "/api/{slug}/look-queue":
        return 200, {"queue": cli.look_queue(data)}

    if route == "/api/{slug}/validate":
        schema_status: str = "skipped"
        schema_error: str | None = None
        if cli.HAS_JSONSCHEMA:
            try:
                from jsonschema import ValidationError as _ValidationError
                from jsonschema import validate as _validate

                with open(cli.SCHEMA_PATH, encoding="utf-8") as f:
                    schema = json.load(f)
                _validate(instance=data, schema=schema)
                schema_status = "ok"
            except _ValidationError as e:
                schema_status = "invalid"
                schema_error = str(e.message)
        errors, warnings = cli.semantic_errors(data)
        if schema_error:
            errors = [f"schema: {schema_error}"] + errors
        ok = not errors and schema_status != "invalid"
        payload: dict = {"ok": ok, "errors": errors, "warnings": warnings,
                         "schema": schema_status}
        return (200 if ok else 422), payload

    if route == "/api/{slug}/parallel":
        tiers = cli.resolved_tiers(data, todo_path)
        ready_ids = {t["id"] for t in cli.ready_tasks(data)}
        return 200, {
            name: [dict(cli.task_summary(t, tiers), ready=t["id"] in ready_ids)
                   for t in tasks]
            for name, tasks in cli.parallel_groups(data).items()
        }

    if route == "/api/{slug}/sidebar":
        from pathlib import Path

        from tidetable import runs
        from tidetable import sidebar as sidebar_mod

        def _dim(name: str, default: int) -> int:
            try:
                value = int(query.get(name, ""))
            except ValueError:
                return default
            return value if value > 0 else default

        # The hub knows the checkout for this slug, so it can read TKRun state too.
        run = runs.find_state(Path(todo_path).resolve().parent) if todo_path else None
        return 200, sidebar_mod.sidebar_payload(data, _dim("width", 80), _dim("height", 40), run)

    if route == "/api/{slug}/sessions":
        db = _resolve_sessions_db(registry, sessions_db)
        return 200, {"slug": slug, "sessions": sessions_store.list_sessions(db, slug)}

    if route == "/api/{slug}/base":
        return 200, {"slug": slug, "base": event_base(todo_path)}

    if route == "/api/{slug}/conflicts":
        return 200, {"path": str(cli.conflicts_path(todo_path)),
                     "conflicts": cli.read_conflicts(todo_path)}

    return 404, {"error": f"unknown route: {route}"}


def event_base(todo_path: str) -> int:
    """The hub's version for a slug: how many events its log holds.

    A write carries the base it saw when it decided; the hub compares it with
    this count to tell whether the task moved underneath the writer. Every hub
    write advances it or fails (`_commit`). A write by the local CLI beside the
    hub counts only if its event was logged.
    """
    return len(cli.read_events(todo_path))


#: A base that is not a non-negative integer.
_BAD_BASE = object()


def _parse_base(value: object) -> object:
    """``None`` when absent, an ``int`` when valid, else ``_BAD_BASE``."""
    if value is None or (isinstance(value, str) and value.strip() == ""):
        return None
    if isinstance(value, bool):
        return _BAD_BASE
    try:
        base = int(str(value).strip())
    except ValueError:
        return _BAD_BASE
    return base if base >= 0 else _BAD_BASE


def _stale_base(todo_path: str, route: str, task_id: str, base: int, owner: str,
                body: Mapping[str, object], *,
                keep_none: bool = False) -> tuple[int, dict] | None:
    """409 when ``task_id`` changed after ``base``; the refusal goes on the conflict list.

    Called inside the write lock, so the events read here are the ones the
    write would land after. A base beyond the log (rotated, or from another
    hub) is a conflict too: the hub cannot vouch for what the writer saw.
    Nothing ever replays a recorded conflict; a person reads the list and
    decides.

    ``keep_none`` keeps null fields in the recorded request: to ``edit`` a
    null is a ``--clear-*`` and dropping it would misreport what was refused.
    """
    events = cli.read_events(todo_path)
    current = len(events)
    since = [e for e in events[base:] if e.get("task") == task_id] if base <= current else []
    if base <= current and not since:
        return None
    cli.append_conflict(todo_path, {
        "at": cli.utc_now(),
        "route": route.rsplit("/", 1)[-1],
        "task": task_id,
        "owner": owner,
        "base": base,
        "current": current,
        "changed_by": [{k: e.get(k) for k in ("at", "event", "owner", "from", "to")
                        if e.get(k) is not None} for e in since],
        "request": {k: v for k, v in body.items() if keep_none or v is not None},
    })
    return 409, {"conflict": True, "task": task_id, "base": base, "current": current}


class BadRequest(ValueError):
    """A request body field of the wrong type; answered with a 400."""


def _str_list(body: Mapping[str, object], *names: str) -> list[str]:
    """The first of `names` that is set, as a list of strings. A bare string is a list of one."""
    for name in names:
        value = body.get(name)
        if value is None or value == "":
            continue
        if isinstance(value, str):
            return [value]
        if isinstance(value, list) and all(isinstance(v, str) for v in value):
            return list(value)
        raise BadRequest(f"{name} must be a list of strings")
    return []


def _opt_str(body: Mapping[str, object], *names: str, choices: tuple[str, ...] = ()) -> str | None:
    """The first of `names` that is set, as a string, or None."""
    for name in names:
        value = body.get(name)
        if value is None or value == "":
            continue
        if not isinstance(value, str):
            raise BadRequest(f"{name} must be a string")
        if choices and value not in choices:
            raise BadRequest(f"invalid {name}: {value}")
        return value
    return None


def _schedule(body: Mapping[str, object], keys: tuple[str, ...] = cli.SCHEDULE_FIELDS) -> dict:
    """The schedule fields in a body, checked. A null stays, so `edit` can clear with it."""
    fields = {key: body[key] for key in keys if key in body}
    problems = cli.schedule_errors({k: v for k, v in fields.items() if v is not None})
    if problems:
        raise BadRequest("; ".join(problems))
    return fields


_COMPLEXITIES = ("Low", "Medium", "High", "Very High")
_AGENT_TIERS = ("basic_dev_agent", "mid_dev_agent", "pro_dev_agent", "flagship")


def _commit(data: dict, todo_path: str, event: str, **fields: object) -> None:
    """Save a write and its event as one step (`jsonio.commit`). Every hub write goes through here.

    ``_stale_base`` counts events, so a write whose event was lost would let the
    next stale write through as fresh.
    """
    jsonio.commit(data, todo_path, cli.event_payload(event, **fields))


def _body_truthy(value: object) -> bool:
    return str(value or "").strip().lower() in ("1", "true", "yes", "on")


def _body_extras(body: Mapping[str, object]) -> dict:
    """repo/branch/agent audit extras passed through into the event log."""
    extras: dict = {}
    for key in ("repo", "branch", "agent"):
        value = body.get(key)
        if value is not None and str(value).strip() != "":
            extras[key] = value
    return extras


_FORCE_VERBS = {"start", "done", "reset", "status", "look-defer"}


def _claim_conflict(task: dict, verb: str, owner: str, maintainer: bool, force: bool,
                    bound: bool) -> str | None:
    """Hub-only authorization, after loading the current task under FileLock."""
    if not bound:
        # Legacy force remains available only for legacy work during migration.
        if force and str(task.get("claimed_by", "")).startswith("worker:") and not cli.lease_expired(task):
            return "Recover a bound claim with a Maintainer credential."
        return None
    if task.get("status") == "in_progress":
        if verb == "reset" and maintainer and force:
            return None
        if cli.lease_expired(task) or not task.get("claimed_by"):
            return "Claim expired. Start the task again before changing it."
        if task["claimed_by"] != owner:
            return "Another worker holds this task. Recover it with a Maintainer reset."
    elif not maintainer:
        return "Start the task first. This operation requires your live claim."
    return None


def handle_post(route: str, slug: str | None, body: Mapping[str, object] | None,
                registry: str = DEFAULT_REGISTRY,
                sessions_db: str | None = None, *,
                credential: tokens_store.Credential | None = None) -> tuple[int, dict]:
    """Serve one POST write via the same locked reload-mutate-write path as the CLI.

    Each write holds the module-level ``_WRITE_LOCK`` (in-process threads) and
    ``FileLock`` (across processes), reloads inside the lock via
    ``cli.load_todo``, mutates with the ``cli`` functions the CLI itself uses
    (``set_status``/``claim_task``/``claimable_by``/``add_task``/... — never a
    local reimplementation, so ``set_status`` clearing of ``CLAIM_FIELDS`` and
    ``claimable_by`` lease checks stay enforced), saves with its event via
    ``_commit`` (both or neither); the event names the actor plus any
    repo/branch/agent extras from the body.

    Returns (status, payload) where payload matches the CLI --json shape for
    the same mutation. Raises ``LockTimeout`` or ``WriteFailed`` when nothing
    could be saved; the HTTP layer answers those with a 503.
    """
    try:
        return _handle_post(route, slug, body, registry, sessions_db, credential)
    except BadRequest as e:
        return 400, {"error": str(e)}


def _handle_post(route: str, slug: str | None, body: Mapping[str, object] | None,
                 registry: str, sessions_db: str | None,
                 credential: tokens_store.Credential | None) -> tuple[int, dict]:
    if slug is None:
        return 400, {"error": "missing slug"}
    todo_path = todo_path_for_slug(slug, registry)
    if todo_path is None:
        return 404, {"error": f"unknown slug: {slug}"}
    data_in: dict = dict(body or {})
    owner = str(data_in.get("owner") or data_in.get("actor") or cli.default_owner())
    extras = _body_extras(data_in)
    verb = route.rsplit("/", 1)[-1]
    maintainer = False
    if credential and credential.principal:
        owner = credential.worker(slug)
        maintainer = "Maintainer" in credential.roles[slug]
        data_in.update(owner=owner, actor=credential.principal, agent_id=owner, worker=owner)
        extras.update(actor=credential.principal, worker=owner)
        if verb == "heartbeat":
            # Presence is not a lease. Only a successful start sets the session task.
            for key in ("task", "task_id", "id", "lease_expires_at"):
                data_in.pop(key, None)
        if _body_truthy(data_in.get("force")):
            if not maintainer:
                return 403, {"error": "Missing project permission"}
            if verb not in _FORCE_VERBS:
                return 400, {"error": "Force is not supported for this operation"}
            reason = data_in.get("reason")
            if not isinstance(reason, str) or not reason.strip():
                return 400, {"error": "Force requires a nonempty reason"}
            extras.update(reason=reason.strip(), outcome="applied")
    elif owner.strip().startswith("worker:"):
        return 403, {"error": "Reserved worker identity"}
    base = _parse_base(data_in.get("base"))
    if base is _BAD_BASE:
        return 400, {"error": "base must be a non-negative integer (GET /api/<slug>/base)"}
    db = _resolve_sessions_db(registry, sessions_db)

    if route == "/api/{slug}/heartbeat":
        agent_id = str(data_in.get("agent_id") or data_in.get("owner")
                       or data_in.get("agent") or cli.default_owner()).strip()
        if not credential and agent_id.startswith("worker:"):
            return 403, {"error": "Reserved worker identity"}
        if not agent_id:
            return 400, {"error": "missing agent_id"}
        task_id = _text(data_in.get("task") or data_in.get("task_id")
                        or data_in.get("id"))
        try:
            session = sessions_store.upsert_heartbeat(
                db, agent_id, slug, task_id,
                repo=_text(data_in.get("repo")),
                branch=_text(data_in.get("branch")),
                worktree=_text(data_in.get("worktree")),
                host=_text(data_in.get("host")) or socket.gethostname(),
                model=_text(data_in.get("model")),
                detail=_text(data_in.get("detail")),
                lease_expires_at=_text(data_in.get("lease_expires_at")),
            )
        except ValueError as e:
            return 400, {"error": str(e)}
        return 200, {"session": session}

    if route == "/api/{slug}/start":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        try:
            lease = int(data_in.get("lease") or data_in.get("lease_minutes")
                        or cli.default_lease_minutes())
        except (TypeError, ValueError):
            lease = cli.default_lease_minutes()
        if lease <= 0:
            lease = cli.default_lease_minutes()
        force = _body_truthy(data_in.get("force"))
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                phase, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                if isinstance(base, int):
                    stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                    if stale:
                        return stale
                refusal = cli.start_refusal(task)
                if refusal:
                    return 409, {"error": refusal}
                if credential:
                    extras["previous_holder"] = task.get("claimed_by")
                stolen_from = None
                refreshed = False
                if task.get("status") == "in_progress":
                    holder = task.get("claimed_by")
                    if holder == owner:
                        refreshed = not credential or not cli.lease_expired(task)
                    elif not cli.claimable_by(task, owner):
                        return 409, {
                            "error": f"task {task_id} is held by {holder} "
                                     f"until {task.get('lease_expires_at')}.",
                        }
                    else:
                        stolen_from = holder
                previous = task.get("status")
                blocked = cli.unmet_prereqs(data, task, phase)
                if blocked and not force:
                    return 422, {"error": f"task {task_id} is blocked by: {', '.join(blocked)}"}
                cli.set_status(data, task_id, "in_progress")
                cli.claim_task(task, owner, lease)
                _commit(data, todo_path, "start", task=task_id, owner=owner,
                        **{"from": previous, "to": "in_progress"},
                        lease_expires_at=task.get("lease_expires_at"),
                        stolen_from=stolen_from,
                        forced=True if blocked or (credential and force) else None,
                        **extras)
                if credential and stolen_from:
                    _note_release(db, stolen_from, slug, task_id)
                _note_heartbeat(db, owner, slug, data_in, task_id,
                                task.get("lease_expires_at"))
                return 200, {
                    "task": task_id,
                    "owner": owner,
                    "lease_expires_at": task.get("lease_expires_at"),
                    "refreshed": refreshed,
                    "stolen_from": stolen_from,
                }

    if route == "/api/{slug}/done":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        force = _body_truthy(data_in.get("force"))
        changelog = data_in.get("changelog")
        changelog_text = str(changelog) if changelog is not None else None
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                phase, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                if task.get("status") == "done":
                    return 200, {
                        "task": task_id,
                        "already_done": True,
                        "unblocked": [],
                        "changelog_filed_under": None,
                        "phase": phase["id"] if phase else None,
                        "phase_complete": bool(phase and cli.phase_is_complete(phase)),
                        "release_ready": False,
                        "release": cli.release_state(phase) if phase else None,
                    }
                # After already_done, so a retried done stays idempotent.
                if isinstance(base, int):
                    stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                    if stale:
                        return stale
                conflict = _claim_conflict(task, verb, owner, maintainer, force, bool(credential))
                if conflict:
                    return 409, {"error": conflict}
                if credential:
                    extras["previous_holder"] = task.get("claimed_by")
                holder = task.get("claimed_by")
                if (task.get("status") == "in_progress" and holder and holder != owner
                        and not cli.lease_expired(task) and not force):
                    return 409, {
                        "error": f"task {task_id} is held by {holder}, not {owner}.",
                    }
                blocked = cli.unmet_prereqs(data, task, phase)
                if blocked and not force:
                    return 422, {
                        "error": f"task {task_id} has unmet prerequisites: {', '.join(blocked)}",
                    }
                if changelog_text:
                    task["changelog"] = changelog_text
                previous = task.get("status")
                cli.set_status(data, task_id, "done")
                filed_under = cli.collect_changelog(data, phase, task)
                unblocked = cli.unblocked_by(data, task_id)
                phase_done = cli.phase_is_complete(phase)
                release = cli.release_state(phase) if phase_done else None
                _commit(data, todo_path, "done", task=task_id, owner=owner,
                        **{"from": previous, "to": "done"},
                        changelog=changelog_text,
                        filed_under=filed_under,
                        phase_complete=True if phase_done else None,
                        forced=True if blocked or (credential and force) else None,
                        **extras)
                _note_release(db, owner, slug, task_id if credential else None)
                return 200, {
                    "task": task_id,
                    "unblocked": [{"id": t["id"], "title": t.get("title", "")}
                                  for t in unblocked],
                    "changelog_filed_under": filed_under,
                    "phase": phase["id"],
                    "phase_complete": phase_done,
                    "release_ready": bool(release and release["tag_on_complete"]),
                    "release": release,
                }

    if route == "/api/{slug}/reset":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        # Reset throws away someone's claim or finished work, so it never runs blind.
        if base is None:
            return 428, {"error": "reset needs base=<event count> "
                                  "(GET /api/<slug>/base when you decide)"}
        force = _body_truthy(data_in.get("force"))
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                _, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                if stale:
                    return stale
                conflict = _claim_conflict(task, verb, owner, maintainer, force, bool(credential))
                if conflict:
                    return 409, {"error": conflict}
                if credential:
                    extras["previous_holder"] = task.get("claimed_by")
                previous = task.get("status")
                held_by = task.get("claimed_by")
                if (previous == "in_progress" and held_by and held_by != owner
                        and not cli.lease_expired(task) and not force):
                    return 409, {
                        "error": f"task {task_id} is held by {held_by} until "
                                 f"{task.get('lease_expires_at')}; reset refused.",
                    }
                cli.set_status(data, task_id, "pending")
                _commit(data, todo_path, "reset", task=task_id, owner=owner,
                        **{"from": previous, "to": "pending"},
                        released_claim=held_by, forced=True if credential and force else None,
                        **extras)
                _note_release(db, (held_by or owner) if credential else owner, slug,
                              task_id if credential else None)
                return 200, {
                    "task": task_id,
                    "from": previous,
                    "to": "pending",
                    "released_claim": held_by,
                }

    if route == "/api/{slug}/status":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        status = str(data_in.get("status") or data_in.get("to") or "").strip()
        moved_to = data_in.get("moved_to") or data_in.get("movedTo")
        moved_to_text = str(moved_to).strip() if moved_to else None
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        if not status:
            return 400, {"error": "missing status"}
        if status not in cli.RETIRE_STATUSES:
            return 400, {"error": f"status only retires a task "
                                  f"({' or '.join(cli.RETIRE_STATUSES)}), not {status!r}. "
                                  "Use start, done, look-defer, look-clear or reset."}
        force = _body_truthy(data_in.get("force"))
        if status == "moved" and not moved_to_text:
            return 400, {"error": "--moved-to is required when setting status to moved"}
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                _, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                if moved_to_text and cli.find_task(data, moved_to_text)[1] is None:
                    return 404, {"error": f"moved_to target {moved_to_text} does not exist"}
                if isinstance(base, int):
                    stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                    if stale:
                        return stale
                conflict = _claim_conflict(task, verb, owner, maintainer, force, bool(credential))
                if conflict:
                    return 409, {"error": conflict}
                if credential:
                    extras["previous_holder"] = task.get("claimed_by")
                held = cli.live_claim_refusal(task, owner)
                if held and not force:
                    return 409, {"error": f"{held}; status refused."}
                previous = task.get("status")
                held_by = task.get("claimed_by")
                cli.set_status(data, task_id, status, moved_to_text)
                _commit(data, todo_path, "status", task=task_id, owner=owner,
                        **{"from": previous, "to": status},
                        moved_to=moved_to_text, released_claim=held_by,
                        forced=True if held or (credential and force) else None,
                        **extras)
                if credential:
                    _note_release(db, owner, slug, task_id)
                return 200, {
                    "task": task_id,
                    "from": previous,
                    "to": status,
                    "moved_to": moved_to_text,
                }

    if verb in ("add", "move"):
        phase_id = _opt_str(data_in, "phase", "phase_id")
        options = {key: _opt_str(data_in, key) for key in ("before", "after", "position")}
        options["next_task"] = _body_truthy(data_in.get("next"))

    if route == "/api/{slug}/move":
        task_id = _opt_str(data_in, "task", "task_id", "id")
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        with _WRITE_LOCK, FileLock(todo_path):
            data = cli.load_todo(todo_path)
            if isinstance(base, int):
                stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                if stale:
                    return stale
            try:
                result = cli.move_task(data, task_id, phase_id, **options)
            except ValueError as exc:
                return (404 if str(exc).endswith("not found") else 400), {"error": str(exc)}
            _commit(data, todo_path, "move", owner=owner, **result, **extras)
            return 200, result

    if route == "/api/{slug}/add":
        title = str(data_in.get("title") or "").strip()
        if not phase_id and not any(options.values()):
            return 400, {"error": "missing phase=<id>"}
        if not title:
            return 400, {"error": "missing title"}
        prereqs = _str_list(data_in, "prerequisites", "prereq")
        touches = _str_list(data_in, "touches")
        success = _str_list(data_in, "success")
        goal = _opt_str(data_in, "goal")
        complexity = _opt_str(data_in, "complexity", choices=_COMPLEXITIES)
        parallel_group = _opt_str(data_in, "parallel_group", "parallelGroup")
        schedule = _schedule(data_in)
        tier_name = _opt_str(data_in, "tier", "agent_tier", "agentTier", choices=_AGENT_TIERS)
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                tiers = cli.resolved_tiers(data, todo_path)
                for dep in prereqs:
                    if cli.find_task(data, dep)[1] is None:
                        return 404, {"error": f"prerequisite {dep} does not exist"}
                # A body "agent" is the audit identity for the event log, not a
                # tier — only reuse it as the tier when it names a known tier.
                agent_field = data_in.get("agent")
                if tier_name is None and isinstance(agent_field, str):
                    if agent_field in _AGENT_TIERS:
                        tier_name = agent_field
                try:
                    phase, index = cli.placement(data, phase_id, **options)
                except ValueError as exc:
                    return (404 if str(exc).endswith("not found") else 400), {"error": str(exc)}
                phase_id = phase["id"]
                task = cli.add_task(
                    data,
                    phase_id,
                    title,
                    index=index,
                    goal=goal,
                    prerequisites=prereqs,
                    complexity=complexity,
                    agent=tier_name,
                    parallel_group=parallel_group,
                    touches=touches,
                    success=success,
                    tiers=tiers,
                    **schedule,
                )
                if task is None:
                    return 404, {"error": f"phase {phase_id} not found"}
                event_fields: dict = {
                    "task": task["id"],
                    "owner": owner,
                    "to": "pending",
                    "complexity": task.get("complexity"),
                    "agent": task.get("agent"),
                }
                # Body extras win so repo/branch/agent audit fields always land.
                event_fields.update(extras)
                if index is not None:
                    event_fields["index"] = index
                _commit(data, todo_path, "add", **event_fields)
                return 200, {
                    "task": cli.task_summary(task, tiers),
                    "id": task["id"],
                    "phase": phase_id,
                }

    if route == "/api/{slug}/add-phase":
        phase_id = str(data_in.get("phase") or data_in.get("phase_id")
                       or data_in.get("id") or "").strip()
        title = str(data_in.get("title") or "").strip()
        if not phase_id:
            return 400, {"error": "missing phase=<id>"}
        if not title:
            return 400, {"error": "missing title"}
        if not cli.PHASE_ID_RE.match(phase_id):
            return 400, {"error": f"invalid phase id {phase_id} (want MAJOR.MINOR)"}
        prereqs = _str_list(data_in, "prerequisites", "prereq")
        goal = _opt_str(data_in, "goal")
        after = data_in.get("after")
        after = str(after).strip() if after else None
        before = data_in.get("before")
        before = str(before).strip() if before else None
        if after and before:
            return 400, {"error": "--after and --before are mutually exclusive"}
        schedule = _schedule(data_in, cli.WHEN_FIELDS)
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                ids = {p.get("id") for p in data.get("phases", [])}
                if phase_id in ids:
                    return 409, {"error": f"phase {phase_id} already exists"}
                for dep in prereqs:
                    if dep not in ids:
                        return 404, {"error": f"prerequisite phase {dep} does not exist"}
                anchor = after or before
                if anchor and anchor not in ids:
                    return 404, {"error": f"anchor phase {anchor} not found"}
                phase = cli.add_phase(
                    data,
                    phase_id,
                    title,
                    goal=goal,
                    prerequisites=prereqs,
                    after=after,
                    before=before,
                    **schedule,
                )
                if phase is None:
                    return 409, {"error": f"phase {phase_id} already exists"}
                event_fields: dict = {
                    "phase": phase["id"],
                    "owner": owner,
                    "title": phase.get("title", ""),
                }
                event_fields.update(extras)
                _commit(data, todo_path, "add-phase", **event_fields)
                return 200, {"phase": phase, "id": phase["id"]}

    if route == "/api/{slug}/look-defer":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        note = _text(data_in.get("note"))
        force = _body_truthy(data_in.get("force"))
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                phase, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                previous = task.get("status")
                if previous == "done":
                    return 200, {
                        "task": task_id,
                        "already_done": True,
                        "from": previous,
                        "to": previous,
                    }
                # After already_done, which writes nothing, as done does.
                if isinstance(base, int):
                    stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                    if stale:
                        return stale
                conflict = _claim_conflict(task, verb, owner, maintainer, force, bool(credential))
                if conflict:
                    return 409, {"error": conflict}
                if credential:
                    extras["previous_holder"] = task.get("claimed_by")
                # The same checks as done: a deferred task unblocks dependents as done does.
                if previous in cli.RETIRE_STATUSES:
                    return 409, {"error": f"task {task_id} is {previous}. Use reset to reopen it first."}
                held = cli.live_claim_refusal(task, owner)
                if held and not force:
                    return 409, {"error": f"{held}; pass force to defer someone else's claim."}
                blocked = cli.unmet_prereqs(data, task, phase)
                if blocked and not force:
                    return 422, {"error": f"task {task_id} has unmet prerequisites: "
                                          f"{', '.join(blocked)}"}
                cli.set_status(data, task_id, cli.LOOK)
                task["human_look"] = note or task.get("human_look", "")
                _commit(data, todo_path, "look_defer", task=task_id, owner=owner,
                        **{"from": previous, "to": cli.LOOK}, note=note,
                        forced=True if held or blocked or (credential and force) else None,
                        **extras)
                if credential:
                    _note_release(db, owner, slug, task_id)
                return 200, {
                    "task": task_id,
                    "from": previous,
                    "to": cli.LOOK,
                    "note": task["human_look"],
                }

    if route == "/api/{slug}/look-clear":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        reject = _body_truthy(data_in.get("reject"))
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                _, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                if task.get("status") != cli.LOOK:
                    return 409, {
                        "error": f"task {task_id} is {task.get('status')}, not {cli.LOOK}",
                    }
                # After the look check, so a duplicate clear keeps its plain 409
                # and stays off the conflict list.
                if isinstance(base, int):
                    stale = _stale_base(todo_path, route, task_id, base, owner, data_in)
                    if stale:
                        return stale
                target = "pending" if reject else "done"
                cli.set_status(data, task_id, target)
                task.pop("human_look", None)
                _commit(data, todo_path, "look_clear", task=task_id, owner=owner,
                        **{"from": cli.LOOK, "to": target}, **extras)
                return 200, {
                    "task": task_id,
                    "from": cli.LOOK,
                    "to": target,
                }

    if route == "/api/{slug}/edit":
        task_id = str(data_in.get("task") or data_in.get("task_id")
                      or data_in.get("id") or "").strip()
        if not task_id:
            return 400, {"error": "missing task=<id>"}
        updates: dict = {}
        for key in ("title", "goal", "tests", "complexity", "agent"):
            if key in data_in:
                updates[key] = data_in[key]
        if "parallel_group" in data_in or "parallelGroup" in data_in:
            updates["parallel_group"] = data_in.get(
                "parallel_group", data_in.get("parallelGroup"))
        updates.update(_schedule(data_in, cli.SCHEDULE_FIELDS + cli.ACTUAL_FIELDS))
        for key, aliases in (("touches", ("touches",)),
                             ("success", ("success",)),
                             ("prerequisites", ("prerequisites", "prereq"))):
            for alias in aliases:
                if alias not in data_in:
                    continue
                updates[key] = _str_list(data_in, alias)      # null clears the list
                break
        if not updates:
            return 400, {"error": "nothing to edit; pass at least one field"}
        for key in ("title", "goal", "tests", "parallel_group"):
            if updates.get(key) is not None and not isinstance(updates[key], str):
                return 400, {"error": f"{key} must be a string"}
        if "title" in updates and not _text(updates["title"]):
            return 400, {"error": "title cannot be empty"}
        if "complexity" in updates and updates["complexity"] not in _COMPLEXITIES:
            return 400, {"error": f"invalid complexity: {updates['complexity']}"}
        if "agent" in updates and updates["agent"] not in _AGENT_TIERS:
            return 400, {"error": f"invalid agent: {updates['agent']}"}
        with _WRITE_LOCK:
            with FileLock(todo_path):
                data = cli.load_todo(todo_path)
                _, task = cli.find_task(data, task_id)
                if task is None:
                    return 404, {"error": f"task {task_id} not found"}
                if task_id in updates.get("prerequisites", []):
                    return 400, {"error": f"task {task_id} cannot require itself"}
                for dep in updates.get("prerequisites", []):
                    if cli.find_task(data, dep)[1] is None:
                        return 404, {"error": f"prerequisite {dep} does not exist"}
                if isinstance(base, int):
                    stale = _stale_base(todo_path, route, task_id, base, owner, data_in,
                                        keep_none=True)
                    if stale:
                        return stale
                before, _ = cli.semantic_errors(data)
                cli.edit_task(data, task_id, **updates)
                after, _ = cli.semantic_errors(data)
                introduced = [e for e in after if e not in before]
                if introduced:
                    return 422, {"error": "; ".join(introduced)}
                _commit(data, todo_path, "edit", task=task_id, owner=owner,
                        fields=sorted(updates), **extras)
                tiers = cli.resolved_tiers(data, todo_path)
                return 200, {
                    "task": cli.task_summary(task, tiers),
                    "changed": sorted(updates),
                }


    return 404, {"error": f"unknown route: {route}"}


class _Handler(BaseHTTPRequestHandler):
    """Bearer gate + route table lookup; GET reads delegate to cli via handle_get."""

    server_version = "TideTableServe/0.1"

    def _send_json(self, status: int, payload: dict) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _serve_stream(self, query: dict[str, str], registry: str,
                      identity: DashboardIdentity | None = None) -> None:
        """Emit ``GET /api/stream`` as Server-Sent Events.

        Replay first (events.jsonl tail filtered by ``since``/``Last-Event-ID``),
        then poll the same tail every ``SSE_POLL_INTERVAL`` seconds and emit
        ``data: {json}`` frames, with a ``: heartbeat`` comment every
        ``SSE_HEARTBEAT_INTERVAL`` seconds. Stdlib only; ends on disconnect.
        """
        slugs, cursor = parse_stream_params(query, self.headers)  # type: ignore[arg-type]
        if identity is not None:
            if slugs is None:
                slugs = list(identity.projects)
            forbidden = not slugs or not set(slugs).issubset(identity.projects)
        else:
            slugs, forbidden = stream_scope(
                self.headers,  # type: ignore[arg-type]
                slugs, registry, getattr(self.server, "tokens_db", None))
        if forbidden:
            self._send_json(403, {"error": "forbidden for this project/scope"})
            return
        if slugs is not None and not resolve_stream_slugs(slugs, registry):
            self._send_json(404, {"error": f"unknown slugs: {','.join(slugs)}"})
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.send_header("X-Accel-Buffering", "no")
        self.end_headers()

        def still_allowed() -> bool:
            # A cursor describes every subscribed project, even on a single frame.
            # End the whole subscription if any grant lapses. Reconnect for a new set.
            if identity is None:
                _, denied = stream_scope(self.headers, slugs, registry,
                                         getattr(self.server, "tokens_db", None))
                return not denied
            try:
                current = access.roles(access.database(registry), identity.principal)
            except access.AccessError:
                return False
            return time.time() < identity.expires and set(slugs or ()).issubset(current)

        self.close_connection = True
        try:
            next_beat = time.monotonic() + SSE_HEARTBEAT_INTERVAL
            while still_allowed():
                events, cursor = stream_events_since(slugs, cursor, registry)
                for event, event_id in events:
                    if not still_allowed():
                        return
                    self.wfile.write(format_sse(event, event_id).encode("utf-8"))
                if time.monotonic() >= next_beat:
                    self.wfile.write(b": heartbeat\n\n")
                    next_beat = time.monotonic() + SSE_HEARTBEAT_INTERVAL
                self.wfile.flush()
                time.sleep(SSE_POLL_INTERVAL)
        except (BrokenPipeError, ConnectionResetError, ValueError):
            pass

    def _admin_mint_token(self) -> None:
        """``POST /api/admin/tokens``: mint a machine token for one project.

        Admin only: the shared ``TK_API_TOKEN``. A machine token cannot mint
        more machine tokens, so a leaked project token cannot widen itself.
        """
        from tidetable import mint as mint_cli

        if tokens_store.multi_user():
            self.close_connection = True
            self._send_json(403, {"error": "Use dashboard Credentials in multi-user mode"})
            return

        expected = os.environ.get("TK_API_TOKEN", "")
        presented = _extract_presented(self.headers)  # type: ignore[arg-type]
        try:
            length = max(0, int(self.headers.get("Content-Length", "0") or "0"))
        except ValueError:
            length = 0
        raw = self.rfile.read(min(length, 65536)) if length else b""
        if not expected or not presented or not _same_secret(presented, expected):
            self._send_json(401, {"error": "unauthorized"})
            return
        try:
            body = json.loads(raw.decode("utf-8")) if raw.strip() else None
        except (UnicodeDecodeError, json.JSONDecodeError):
            self._send_json(400, {"error": "invalid JSON body"})
            return
        registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
        request, reason = mint_cli.validate_request(body, mint_cli.registry_slugs(registry))
        if reason:
            self._send_json(400, {"error": reason})
            return
        tokens_db = getattr(self.server, "tokens_db", None) or _resolve_tokens_db(registry)
        tokens_store.init_db(tokens_db)
        _, token, _ = tokens_store.mint_token(
            tokens_db, request["slugs"], request["scopes"], request["days"])
        self._send_json(201, {
            "token": token,
            "slugs": request["slugs"],
            "scopes": request["scopes"],
            "expires_days": request["days"],
        })

    def _admin_register_project(self) -> None:
        """``POST /api/admin/projects``: add a project to the hub registry.

        Admin only, same ``TK_API_TOKEN`` check as the token mint. The registry
        file is the source of truth, so the entry is written there and the
        hub sees it on the next request.
        """
        from tidetable import register as register_cli

        expected = os.environ.get("TK_API_TOKEN", "")
        presented = _extract_presented(self.headers)  # type: ignore[arg-type]
        try:
            length = max(0, int(self.headers.get("Content-Length", "0") or "0"))
        except ValueError:
            length = 0
        raw = self.rfile.read(min(length, 65536)) if length else b""
        if not expected or not presented or not _same_secret(presented, expected):
            self._send_json(401, {"error": "unauthorized"})
            return
        try:
            body = json.loads(raw.decode("utf-8")) if raw.strip() else None
        except (UnicodeDecodeError, json.JSONDecodeError):
            self._send_json(400, {"error": "invalid JSON body"})
            return
        registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
        entry, reason = register_cli.add_project(registry, body)
        if reason:
            status = 409 if "already registered" in reason else 400
            self._send_json(status, {"error": reason})
            return
        self._send_json(201, entry)

    def _refuse_oversized(self, length: int) -> None:
        """413. Discards a moderately oversized body first: closing on unread data resets the
        connection, and the sender would never see the answer."""
        self.close_connection = True
        left = length if length <= _OVERSIZE_DRAIN_LIMIT else 0
        while left > 0:
            chunk = self.rfile.read(min(left, 65536))
            if not chunk:
                break
            left -= len(chunk)
        self._send_json(413, {"error": f"request body is over {_MAX_BODY} bytes"})

    def send_response(self, code: int, message: str | None = None) -> None:
        self._answered = True
        super().send_response(code, message)

    def _handle(self) -> None:
        """Route the request and answer it, whatever goes wrong.

        An exception that leaves a handler closes the socket with no status, which a
        client cannot tell from a network fault.
        """
        self._answered = False
        try:
            self._route()
        except ConnectionError:
            self.close_connection = True          # the client went away
        except access.AccessError as e:
            self._send_json(e.status, {"error": str(e)})
        except LockTimeout as e:
            self._fail(503, "another process is writing this file; nothing was saved, try again", e)
        except WriteFailed as e:
            self._fail(503, "the hub could not write its files; nothing was saved", e)
        except Exception as e:  # noqa: BLE001 - the last stop before a silent disconnect
            self._fail(500, f"internal error ({type(e).__name__}); see the hub's log", e, trace=True)

    def _fail(self, status: int, message: str, cause: Exception, trace: bool = False) -> None:
        """Answer with an error, and tell the operator the request and cause.

        Paths and exception text go to the log only. The query string goes to neither.
        """
        self.close_connection = True
        print(f"{cli.utc_now()} {self.command} {urlsplit(self.path).path!r} -> {status}: "
              f"{type(cause).__name__}: {cause}", file=sys.stderr)
        if trace:
            traceback.print_exception(type(cause), cause, cause.__traceback__, file=sys.stderr)
        if self._answered:
            return                                # headers are out; closing is all that is left
        try:
            self._send_json(status, {"error": message})
        except OSError:
            pass

    def _admin_access(self) -> None:
        body = None
        if self.command == "POST":
            self.close_connection = True
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                length = 0
            if not 0 < length <= 8192 or "Transfer-Encoding" in self.headers:
                self._send_json(400, {"error": "Invalid request size"})
                return
            body = self.rfile.read(length)
        proof = self.headers.get("X-TideTable-Proof", "")
        identity = verify_dashboard(proof, self.path, body)
        if identity is None or "Authorization" in self.headers:
            self._send_json(401, {"error": "Signed dashboard request required"})
            return
        registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
        path = access.database(registry)
        projects = resolve_stream_slugs(None, registry)
        if body is None:
            self._send_json(200, access.overview(path, identity.principal, projects))
            return
        try:
            data = json.loads(body)
        except (ValueError, RecursionError):
            self._send_json(400, {"error": "Invalid JSON"})
            return
        if urlsplit(self.path).path == "/api/credentials":
            from tidetable import mint
            db = _resolve_tokens_db(registry, getattr(self.server, "tokens_db", None))
            self._send_json(200, mint.manage(registry, db, identity.principal, data,
                                             proof.partition(".")[2]))
            return
        access.change(path, identity.principal, data, projects, proof.partition(".")[2])
        self._send_json(200, {"ok": True})

    def _route(self) -> None:
        raw_path = urlsplit(self.path).path
        admin_handler = ADMIN_ROUTES.get((self.command, raw_path))
        if admin_handler:
            # Admin handlers verify signed actions or the separate registration
            # secret. A project credential never authorizes an admin action.
            if access.ROUTE_POLICY.get((self.command, raw_path)) not in ("admin", "personal"):
                self.close_connection = True
                self._send_json(403, {"error": "Missing route policy"})
                return
            getattr(self, admin_handler)()
            return
        route, slug = match_route(self.command, raw_path)
        if route is None:
            # Auth first so scanners cannot probe the route table unauthenticated.
            if not check_bearer(self.headers,  # type: ignore[arg-type]
                                _resolve_tokens_db(
                                    getattr(self.server, "registry", DEFAULT_REGISTRY),
                                    getattr(self.server, "tokens_db", None)),
                                getattr(self.server, "registry", DEFAULT_REGISTRY)):
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"error": "unauthorized"}')
                return
            self._send_json(404, {"error": "not found"})
            return
        policy = access.ROUTE_POLICY.get((self.command, route))
        identity = None
        credential = None
        role_denied = False
        proof = self.headers.get("X-TideTable-Proof")
        if proof is not None:
            identity = verify_dashboard(proof, self.path)
            if self.command != "GET" or identity is None or "Authorization" in self.headers:
                self.close_connection = True
                self._send_json(401, {"error": "invalid dashboard request"})
                return
            registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
            projects = access.roles(access.database(registry), identity.principal)
            identity = DashboardIdentity(identity.principal, identity.expires, tuple(projects))
            forbidden = slug is not None and not access.permits(
                self.command, route, projects.get(slug, []))
            ok = not forbidden
        else:
            required_scope = "read" if self.command == "GET" else "write"
            registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
            credential = _credential(self.headers, registry, getattr(self.server, "tokens_db", None))
            if credential is None:
                ok, forbidden = check_bearer(self.headers), False
            else:
                ok = credential.permits(slug, required_scope)
                if ok and slug is not None and credential.principal:
                    role_denied = not access.permits(self.command, route, credential.roles.get(slug, []))
                    ok = not role_denied
                forbidden = not ok
        if ok and policy not in ("read", "work", "review", "manage"):
            ok, forbidden = False, True
        if not ok:
            # Drain the request body first: closing with it unread makes the kernel reset the
            # connection, and a POST client then sees ECONNRESET instead of the 401/403.
            # The read is capped because the caller is unauthenticated; a larger body is
            # left unread and the connection closed, which is the old behaviour.
            try:
                length = max(0, int(self.headers.get("Content-Length", "0") or "0"))
                if length <= _UNAUTH_DRAIN_LIMIT:
                    self.rfile.read(length)
                else:
                    self.close_connection = True
            except (ValueError, OSError):
                pass
            message = "forbidden for this project/scope" if forbidden else "unauthorized"
            self._send_json(403 if forbidden else 401,
                            {"error": "Missing project permission" if role_denied else message})
            return
        if self.command == "GET" and route == "/api/stream":
            query = dict(parse_qsl(urlsplit(self.path).query, keep_blank_values=True))
            registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
            self._serve_stream(query, registry, identity)
            return
        if self.command == "GET" and route.startswith("/api/"):
            query = dict(parse_qsl(urlsplit(self.path).query, keep_blank_values=True))
            registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
            sessions_db = getattr(self.server, "sessions_db", None)
            if route == "/api/{slug}/next" and slug:
                if credential and credential.principal:
                    query["owner"] = credential.worker(slug)
                elif identity or query.get("owner", "").strip().startswith("worker:"):
                    query.pop("owner", None)
            try:
                visible = None
                if route == "/api/projects":
                    if identity:
                        visible = list(identity.projects)
                    elif credential:
                        visible = credential.slugs
                status, payload = handle_get(
                    route, slug, query, registry, sessions_db, visible)
            except FileNotFoundError as e:
                self._send_json(404, {"error": f"not found: {e.filename or e}"})
                return
            except json.JSONDecodeError as e:
                self._send_json(500, {"error": f"invalid JSON: {e}"})
                return
            if status == 200 and slug and route in ("/api/{slug}/list", "/api/{slug}/sidebar"):
                if identity or credential:
                    roles = (projects if identity else credential.roles).get(slug, [])
                    bound = credential and credential.principal
                    writable = credential and credential.permits(slug, "write")
                    payload["access"] = {
                        "principal": identity.principal if identity else credential.principal or None,
                        "roles": sorted(roles),
                        "worker": credential.worker(slug) if bound else None,
                        "actions": sorted(template.rsplit("/", 1)[1]
                                          for method, template in access.ROUTE_POLICY
                                          if method == "POST" and template.startswith("/api/{slug}/")
                                          and writable and (not bound or access.permits(method, template, roles))),
                    }
            self._send_json(status, payload)
            return
        if self.command == "POST" and route.startswith("/api/"):
            registry = getattr(self.server, "registry", DEFAULT_REGISTRY)
            sessions_db = getattr(self.server, "sessions_db", None)
            try:
                length = int(self.headers.get("Content-Length", "0") or "0")
            except ValueError:
                length = 0
            if length > _MAX_BODY:
                self._refuse_oversized(length)
                return
            raw = self.rfile.read(length) if length > 0 else b""
            try:
                body = json.loads(raw.decode("utf-8")) if raw.strip() else {}
            except (UnicodeDecodeError, json.JSONDecodeError) as e:
                self._send_json(400, {"error": f"invalid JSON body: {e}"})
                return
            if not isinstance(body, dict):
                self._send_json(400, {"error": "JSON body must be an object"})
                return
            if credential and credential.principal:
                # Reading the body can block while a credential or grant is revoked.
                credential = _credential(self.headers, registry, getattr(self.server, "tokens_db", None))
                if not credential or not credential.principal:
                    self._send_json(401, {"error": "unauthorized"})
                    return
                if not slug or not credential.permits(slug, "write") or not access.permits(
                        self.command, route, credential.roles.get(slug, []),
                        force=_body_truthy(body.get("force"))):
                    self._send_json(403, {"error": "Missing project permission"})
                    return
            try:
                status, payload = handle_post(route, slug, body, registry, sessions_db,
                                              credential=credential if credential and credential.principal else None)
            except FileNotFoundError as e:
                self._send_json(404, {"error": f"not found: {e.filename or e}"})
                return
            except json.JSONDecodeError as e:
                self._send_json(500, {"error": f"invalid JSON: {e}"})
                return
            self._send_json(status, payload)
            return
        self.send_response(501)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"error": "not implemented yet"}')

    def do_GET(self) -> None:  # noqa: N802
        self._handle()

    def do_POST(self) -> None:  # noqa: N802
        self._handle()

    def log_message(self, *args: object) -> None:
        pass


def main(argv: list[str] | None = None) -> int:
    """Bind the core API and serve until interrupted."""
    args = build_parser().parse_args(argv)
    # Threading: each SSE stream holds its connection open in the poll loop,
    # so a single-threaded server would wedge all other reads/writes behind it.
    # _WRITE_LOCK + FileLock still serialize the write path across threads.
    server = ThreadingHTTPServer((args.bind, args.port), _Handler)
    server.daemon_threads = True
    server.registry = args.registry  # type: ignore[attr-defined]
    server.sessions_db = sessions_db_for_registry(  # type: ignore[attr-defined]
        args.registry, args.sessions_db)
    server.tokens_db = tokens_db_for_registry(  # type: ignore[attr-defined]
        args.registry, args.tokens_db)
    print(f"✓ Serving TideTable core API on {args.bind}:{args.port}")
    print(f"  registry: {args.registry}")
    print(f"  sessions: {server.sessions_db}")
    print(f"  tokens: {server.tokens_db}")
    if not jsonio.events_enabled():
        print("  events: TIDETABLE_EVENTS=0 is ignored for hub writes; stale-write checks need the log")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
