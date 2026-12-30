# AGENTS.md

Rules for any agent working **on** this repository. This is the authoritative
rules file; `CLAUDE.md` only points here.

## What this project is

TideTable is a JSON todo format plus a Python CLI for driving autonomous
agents through a task DAG. A todo file describes a milestone as phases, each
phase holding tasks with stable IDs, prerequisites, and parallel groups. The
CLI answers one question well: *what can be worked on right now?*

It is a tool for agents, so the output contract matters as much as the logic.
Every read command has a `--json` mode; do not break it.

## Layout

```
tidetable/cli.py                    All CLI logic. One file on purpose.
tidetable/agents.py                 Tier -> provider/model resolution
tidetable/integrations.py           `integrations list|install|uninstall` for the sidebar adapters
tidetable/tkrun.py                  Unattended runner TTRun (`run|init|stop|kill|adjudicate`, `tkrun` and `overnight` aliases), the one supervisor
tidetable/runs.py                   Live run state (pid / STOP / KILL / log) read by the sidebar
tidetable/sidebar.py                Budgeted sidebar payload for the harness panels
tidetable/claude_hook.py            Claude Code PreToolUse hook that asks TTRun's adjudicator
tidetable/serve.py                  The hub: single-writer HTTP API over cli.py, no DAG logic
tidetable/sessions.py               Agent presence (one row per agent and project)
tidetable/tokens.py                 Machine tokens; mint.py and register.py are their commands
tidetable/projector.py              Optional Postgres read projection of the hub
tidetable/remote.py                 `--server` client: argv -> hub HTTP route, no logic
tidetable/tui.py                    `tidetable tui`: finds tidetable-tui, builds the (tmux) command line, no logic
tui/                                tidetable-tui, the ratatui front end (Rust, not in the wheel; `cd tui && cargo test`)
tidetable/jsonio.py                 Atomic writes, the file lock, the event log
crates/tidetable-core/              Rust core, development CLI and Axum hub (docs/rust-port.md)
tests/parity/                       Golden fixtures for the Python and Rust executables
tidetable/__main__.py               python -m tidetable
taskerkeeper/                          Pre-0.9 name: aliases every tidetable module, no logic
tidetable/schema/todo-v1.schema.json  JSON Schema (draft 2020-12), package data
scripts/tidetable.py                Forwarding shim, no logic (scripts/taskerkeeper.py is the legacy twin)
ralph/ralph-json.sh                    Thin wrapper that execs the CLI, no logic
skills/tidetable/SKILL.md           Hermes skill describing the format
tests/test_cli.py                      stdlib unittest suite (tests/test_tui.py covers `tidetable tui`)
examples/                              simple-project, zoidmatter-v7
docs/                                  philosophy, integration-guide, permissions, tkrun, memory, module-plan, rust-port, notes
integrations/                          sidebar adapters: opencode, pi, paseo, openchamber, codex
web/                                   SvelteKit read-only dashboard
docker-compose.yml, deploy/            the hub container, its project registry and Postgres migrations
```

## Commands you will need

Use `tidetable` in documentation and scripts. The Python package also installs
`tt` as an alias. For example, `tt run` invokes `tidetable run`.

```bash
python -m unittest discover -s tests -v     # the whole suite, ~5 minutes (tkrun's are slow)
tidetable agents show                    # resolved tier -> provider/model
tidetable validate examples/simple-project.json
pip install .                               # non-editable install must keep working
(cd tui && cargo test && cargo clippy --all-targets -- -D warnings)   # when tui/ changed
(cd tui && cargo test --no-default-features && cargo clippy --no-default-features --all-targets -- -D warnings)
(cd crates/tidetable-core && TIDETABLE_PYTHON=python cargo test && cargo clippy --all-targets -- -D warnings)   # when crates/, jsonio.py, agents.py or cli.py changed
(cd web && npm ci && npm run build && npx svelte-check)               # when web/ changed
```

With the Python fallback, the runner tests spawn `python -m tidetable` from a temp directory, so the package
must be importable there: `pip install .` first, or set `PYTHONPATH` to the
checkout. Without it about 55 tests fail with `No module named tidetable`.

Run both before claiming any change works. `pip install .` matters because the
schema is package data; a change that moves it out of `tidetable/` bricks
every non-editable install.

## Rules

**`remote.py` is a client, not a second implementation.** With `--server` the
CLI maps argv to one `serve` route and prints the JSON it gets back. It holds
no scheduling, claim, or lock logic and must stay that way: the hub's
`handle_get`/`handle_post` over `cli.py` is the only writer. It always sends
`owner` and `host` from the *calling* machine, because the server's defaults
name the server. Remote output is JSON only; a new `serve` route that should be
reachable from the CLI gets a row in `remote.ROUTES` and a test in
`TestRemoteClient`.

**TTRun on a hub keeps the todo off the branch.** With `--server`, `Runner.hub`
is set: `todo_arg` is the slug, `todo_paths` is empty, and `todo_changes()`
returns `[]` — never call `changed_paths(root, [])` for todo files, an empty
pathspec means "everything". The owner includes the hostname. Local mode passes
`--local` to every CLI call; keep it.

**The old name keeps working.** The project was TaskerKeeper before 0.9.0.
`TASKERKEEPER_*` env vars are read through `jsonio.env_get` (new name wins),
`.taskerkeeper/` and `~/.config/taskerkeeper/` apply until the new directory
exists, and `import taskerkeeper` aliases the same module objects. New code
uses the new names; do not add logic to the `taskerkeeper/` shim package, and
do not remove a fallback without a changelog line.

**One implementation of the DAG logic, plus its port.** It lives in `tidetable/cli.py`.
The one permitted copy is `crates/tidetable-core`, which is to replace it (phase 5.0, see
`docs/rust-port.md`). Until then `cli.py` decides: change it first, port the change to the
crate in the same commit, and run `cargo test` there with `TIDETABLE_PYTHON` set.
`tests/parity.rs` runs both on the same files and fails when an answer differs.
`ralph/ralph-json.sh`, `scripts/tidetable.py` and the `taskerkeeper/` package are forwarding shims and
must stay that way. A second implementation in bash/jq existed once, drifted
from the Python within a single release, and disagreed about task ordering and
prerequisite enforcement. Do not reintroduce one.

**Scheduling semantics are the contract.** A task is runnable only when it is
`pending`, every task in its `prerequisites` is `done` or `needs_human_look`, and
every phase in its phase's `prerequisites` is complete. A phase is complete when
all its tasks are `done`, `needs_human_look`, `cancelled`, or `moved`. Only `done`
and `needs_human_look` satisfy a task prerequisite: the look status is done as far
as the graph goes, with a person's check still owed. Changing any of this changes
what every downstream agent does — update `done_task_ids`, `TERMINAL_STATUSES`,
`ready_tasks`, `blockers_for`, the tests, and the README table together.

**Every transition has one verb, and each verb carries its checks.** `start`
(pending or in_progress only), `done` and `look-defer` (no one else's live claim,
no unmet prerequisites, unless `--force`), `look-clear`, `reset`, and `status`,
which only retires (`cancelled`/`moved`) and refuses a live claim. `look-defer`
unblocks dependents like `done`, so it must keep `done`'s checks. Do not widen
`status` back to every status: it let `status <id> pending` do what `reset`
refuses. The checks live in `cli.py` (`start_refusal`, `live_claim_refusal`) and
the hub calls the same helpers.

**`parallel_group` schedules nothing.** It is a label, read only by `parallel`
and `convert`. It used to be documented as making groups run sequentially, which
no code ever did. There is exactly one way to block a task — `prerequisites` —
and exactly one way to decide what runs together — `touches` overlap. Do not add
a second gate to `blockers_for`.

**`planned_start`, `estimate_minutes` and `due` schedule nothing either.** They are for
people and charts. `parse_when` turns a local time into UTC on the calling machine, so
the hub only accepts a date or a zoned timestamp. `started_at` and `completed_at` are what
happened: only `set_status` records them, the first value wins, and `pending` clears both.

**A claim is enforced, not advisory.** `start` writes `claimed_by`,
`claimed_at`, and `lease_expires_at`; anything that leaves `in_progress` clears
all three (`set_status` does it, so do not bypass it). `find_next` may only
return an `in_progress` task that `claimable_by` accepts — the caller's own, or
one whose lease has lapsed. Handing a live claim to a second agent puts two
agents on one task, which is the failure this whole file exists to prevent. A
task with no `lease_expires_at` counts as expired, so pre-0.5 files still work.

**`touches` is scheduling input, not documentation.** `ready --disjoint` and
`next --disjoint` use `paths_conflict` — equal paths, one a directory
containing the other, or patterns that can meet, after `norm_path` — to keep two agents out of the same file, and in-progress
tasks hold their paths. Keep the greedy selection in ID order: a supervisor that
gets a different set each call cannot reason about what it dispatched.

**Never probe a pid with `os.kill(pid, 0)`.** On Windows CPython implements
`os.kill` as `TerminateProcess`, so the POSIX idiom would kill the process it
was checking. `jsonio._pid_alive` uses `OpenProcess`/`GetExitCodeProcess` there
and returns `None` when it cannot tell; a test asserts `os.kill` is never
called. Unknown liveness falls back to lock age, never to "assume dead".

**Never signal a recorded pid without its start time.** Pids are reused. Ask
`runs.runner_process` and signal only when `verified` is true; `alive` is
tri-state there, and None means "treat as running".

**TideTable does not touch git except in `release --tag`.** `done` reports
`release_ready` and stops. The last task of a phase is an ordinary task, and a
tag created as its side effect appears at a moment nobody chose. Keep tagging
behind the explicit command and the explicit flag. The one other exception is
`tkrun.py` (below).

**The event log is append-only and best-effort.** `append_event` swallows its
own IO errors on purpose: losing an audit line must never fail the write that
produced it. Events go to `<file>.events.jsonl`, never into the todo file — the
roadmap stays small and diffable, and a torn append costs one line.

**On the hub the event is part of the write.** The stale-write check counts
events, so `serve.py` saves only through `_commit` (`jsonio.commit`): todo file and
event together, or neither and a 503. Never call `save_todo` or `record_event`
there. Handlers may raise; `_Handler._handle` turns it into a JSON answer.

The Rust port follows the same boundary. Keep `hub/remote.rs` a transport
adapter and route hub mutations through `mutations/hub.rs`. Update
`tests/parity/hub.py` when changing either server's routes.

**Writes are locked and atomic.** Mutating commands go through
`with FileLock(path):`, reload inside the lock, and save via `write_json`, which
writes a temp file and renames. Both live in `tidetable/jsonio.py`. Parallel
agents are the entire point; a plain `open(path, "w")` reintroduces lost updates.
Nothing deletes a lock file outside `FileLock`, which checks and deletes under `_guard`.
`crates/tidetable-core` implements the same protocol and shares files with Python: change the
lock, the guard or the write in both, and run the crate's tests with `TIDETABLE_PYTHON` set.

**TideTable never calls a provider.** `agents.py` resolves a tier to a
provider/model string and hands it to whoever is dispatching. Do not add an SDK
dependency, an API key lookup, or a network call — the supervisor owns that.
Model IDs in `DEFAULT_TIERS` are data, not endorsements; keep them current but
do not build logic around specific ones.

**`tkrun.py` is the only supervisor.** `tidetable run` (aliases
`tkrun run` and `overnight run`) shells out to agent CLIs and to git, because an unattended loop
has to. That is
allowed in exactly that module: it never imports an SDK or reads an API key
(the CLIs own auth), `cli.py` only registers its subparser, and no scheduling
logic may depend on it. It must never touch the base branch or tag, and it
pushes only the run branch, only when the repo's config sets `push`; the
runner, not the agent, owns git history and tidetable state. Everything
repo-specific belongs in `<repo>/.tidetable/tkrun.json`, never in code.

Resolve the Rust core once from `TIDETABLE_RUST` or the source checkout's
Cargo output. Never use a bare `tidetable` from PATH. Keep the Python fallback
and never replay a failed Rust command through it.

Three things it must keep doing, each fixed after it stranded a run:
`run_proc` waits on the process, never on pipe EOF (a daemon that inherits stdout
hung the run); the adjudicator service answers each connection in isolation and
only with the runner's own settings (one bad request ended it); and an exception
after `tk start` resets the task before the run aborts, with a hub `done` or
`look-defer` sent only after the commit. The shell lists are matched per
sub-command; a fast-path allow needs every sub-command listed as written.

**The old name keeps working.** The runner was `overnight` before 0.11.
Keep the `tkrun` and `overnight` command groups as aliases for the top-level runner verbs.
`tidetable/overnight.py` is a shim that
re-exports the *same module object* as `tidetable/tkrun.py` (so monkeypatching
either name affects both), `TKRUN_*` env vars fall back to `OVERNIGHT_*`, and a
legacy `.tidetable/overnight.json` config or `.overnight/` run directory is used
when the new one is absent. Do not remove a fallback without a changelog line.
`tidetable/runs.py` is the one reader of the run directory; `tkrun.py` and the
sidebar both go through it rather than naming `.tkrun`/`.overnight` themselves.

**Config layering is last-wins, and the order is fixed:** built-in, user, repo,
todo file, then a task's own `provider`/`model`. Each config layer contributes
twice — the preset it names, then its own per-tier settings — so an
`agents set` beats an `agents use` in the same scope. `agents show` reports the
source of every resolved setting; keep that attribution working when you touch
`resolve_tiers` or `layers`.

**Every provider preset covers every tier.** `PROVIDER_PRESETS` is keyed by
provider, and each preset must define all four tiers in the schema's `agent`
enum, with its own name as the `provider` on each. A test enforces both. Adding
a provider is a new entry there and a row in the README table — no code.

**Validation has two layers.** JSON Schema checks shape; `semantic_errors`
checks meaning — duplicate IDs, dangling prerequisites, cycles, task IDs that
disagree with their phase, `moved` without `moved_to`. New structural
invariants belong in `semantic_errors` with a test, not in prose.

**Timestamps are `...Z`.** `utc_now()` produces them. Examples use the same
form; do not write `+00:00`.

**Keep the glyphs** (`✓ ✗ ► · → ═ ─ •`). stdout/stderr are reconfigured to
UTF-8 with `errors="replace"` at import, which is what makes them safe on
Windows cp1252 consoles. Do not strip to ASCII, and do not remove the
reconfigure block.

**Docs must match the code.** This repo previously advertised commands that did
not exist. If you add, rename, or remove a command, update `README.md`,
`skills/tidetable/SKILL.md`, `docs/integration-guide.md`, and `CHANGELOG.md`
in the same change.

**The TUI never writes a todo file directly.** `tui/` delegates reads and actions to
`tidetable-core` locally, the `tidetable --local` CLI with `--no-default-features`, or the
hub with `--server`. The only file the UI writes itself is the
review-tick sidecar, and not under `--read-only`. A hub token is checked for header-safe
characters before use, because ureq's header error quotes the header. Every action has a hub route: start, done, look-defer, look-clear
(handled by `handle_post`, never by a second DAG implementation). Hub mode resolves the
project slug from the argument, `$TIDETABLE_PROJECT`, `.tidetable/config.json`, then
`GET /api/projects` (token-scoped); it never reads git remotes. 401/403 stop the refresh
loop instead of backing off. A test greps the data layer for write APIs. A new hub read goes in
`remote.ROUTES` and `serve.ROUTES` with a `TestRemoteClient` test.

**Do not hand-roll a ratatui widget before checking the index.** Read
`../clawffice/clawffice-design/skills/ratatui-modern-ui/SKILL.md` §6 (component index: built-in,
third-party, ratcn) before writing a widget or a pointer handler. Ratatui built-ins are render-only
and never hit-test; a stateful crate (`tui-widget-list`, `ratatui-textarea`) owns its own hit test,
so prefer it. When chrome must stay hand-rolled (tabs, dividers, the confirm dialog), the stored
rects are a z-ordered layer stack tested top-down, and an overlay layer absorbs mouse events (push `Hit::Cover` when you draw one) — a
flat `Vec<(Rect, Hit)>` lets a click on a dialog land on the row behind it. A new crate is named,
with its index row, in the commit message.

**Every behavior change gets a test.** `tests/test_cli.py` is stdlib
`unittest`, so it runs with no dev dependencies. Keep it that way.

## Conventions

- Python ≥ 3.10, `from __future__ import annotations`, 4-space indent, type
  hints on function signatures.
- Tests that touch agent config must set `TIDETABLE_CONFIG_HOME` to a temp
  directory. A test that reads the developer's real `~/.config` is a bug.
- Every test module imports `tests/hermetic.py` first (the `try: from . import
  hermetic` block at the top). It strips `TIDETABLE_*`, `TASKERKEEPER_*`,
  `TKRUN_*`, `OVERNIGHT_*` and `TK_*` from the environment and points
  `TIDETABLE_CONFIG_HOME` at a throwaway directory, so a shell exported at a
  hub cannot route tests to it. A new test module copies that block; a test
  that needs one of those variables sets it under `mock.patch.dict`.
- The only runtime dependency is `jsonschema`. Do not add more without a reason
  that survives "could the stdlib do this".
- Comments explain *why*, not *what*. The existing ones flag the bug a piece of
  code prevents; match that.
- Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`, `chore:`).
- Bump the version everywhere at once: `version` in `pyproject.toml`,
  `__version__` in `tidetable/__init__.py`, `tui/Cargo.toml` and
  `crates/tidetable-core/Cargo.toml` with their `Cargo.lock` entries, and the Codex plugin's `plugin.json`. Move the
  `CHANGELOG.md` entries from Unreleased to a dated heading, then tag `vX.Y.Z`.

## Working on a TideTable todo file

One project, one todo file (`docs/todo.json` here). Add new work as a phase in
that file; never split by size or topic, because separate files overlap and make
the bare `tidetable ready` refuse ("more than one todo file found"). Size costs
nothing: query with `tidetable ready|list` or `jq`, don't read the whole file.

When driving a project's roadmap (this repo's own, or another's):

```bash
tidetable ready docs/todo-v7.json --json   # fan these out in parallel
tidetable start docs/todo-v7.json 7.0.1    # claim before working
tidetable done docs/todo-v7.json 7.0.1 --changelog "Added the Go SDK"
```

Claim with `start` before doing the work, so a second agent does not pick up the
same task. If a session dies mid-task, the task stays `in_progress` — `next`
surfaces it first for resumption, and `reset` returns it to `pending`.

Never renumber task IDs. Insert new tasks with new IDs; retire old ones with
`status moved --moved-to <id>` or `status cancelled`.

## Known gaps

Tracked in `docs/memory.md` under "Known Gaps". `docs/notes.md` is an external
code review of v0.1; the issues it raises were fixed in v0.2, so read it as
history rather than a task list.
