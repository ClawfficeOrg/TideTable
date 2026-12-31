# TideTable Integration Guide

Use `tidetable` in scripts. The Python package also installs `tt` as an alias,
so `tt run` and `tidetable run` start the same supervisor. The supervisor
runs in Python and uses the Rust core when available.

The Rust development binary identifies
itself with `(rust)` in `--version`. It supports explicit local paths, the hub
client and [serving the hub](#serving-the-hub).

## Remote machines (hub client)

Point any machine at a `tidetable serve` hub; the todo file stays on the hub and
the `todo_file` argument becomes the project slug:

```bash
export TIDETABLE_SERVER=https://tk.example.com
export TIDETABLE_TOKEN=tk_xxxxxxxx.…      # a personal or agent token from Credentials

tidetable ready tidetable --disjoint
tidetable start tidetable 1.1.2 --lease 60
tidetable done  tidetable 1.1.2 --changelog "..."
```

Use one bound credential per worker. Reuse it across commands. A different
credential for the same account cannot resume the claim. For recovery, a
Maintainer uses `reset --force --reason "Worker retired"` with a current base.
See [claims and recovery](multi-user.md#claims-and-recovery).

To run the unattended runner against a hub project from a local checkout:

```bash
tidetable run tidetable --repo ~/code/myrepo --hours 4   # slug, not a path
tidetable stop tidetable --repo ~/code/myrepo
```

Claims and `done` go to the hub; code, gates and commits stay in a local
worktree. Harness sidebars (Paseo `server`/`token` settings, or exported
`TIDETABLE_SERVER` / `TIDETABLE_TOKEN` / `TIDETABLE_TODO=<slug>` for OpenCode and
pi) read the hub's `/api/<slug>/sidebar`.

Output is the hub's JSON; exit codes match the local commands. Use `--local`
to ignore `$TIDETABLE_SERVER` for one call. A server that only comes from the
environment is also ignored when `todo_file` is an existing file, so a path
still means a local file with the variable exported; pass `--server`
explicitly to send a name that is also a file as a slug. The hub must be reachable over
HTTPS with the bearer token — the API is never exposed unauthenticated.

## Standalone Usage

TideTable works as a standalone tool. No frameworks or platforms required.

Every command (including `run|init|stop|kill|adjudicate`) takes the todo
file as an optional argument. Omitted, it uses the one `todo*.json` in `.`,
`docs/` or `.tidetable/` (searched in that order, first directory with a match
wins), asks for a path on a terminal when none exists, and errors when stdin is
not a terminal. Several matches in one directory is an error until multi-file
phases exist.

### Quick Start

```bash
git clone https://github.com/ClawfficeOrg/TideTable.git
cd TideTable
pip install .

# Validate a todo file (schema + semantic checks)
tidetable validate my-todo.json

# Everything that can start right now
tidetable ready my-todo.json

# The one task to pick up (resumes your own in_progress task if there is one)
tidetable next my-todo.json

# Claim it, then finish it
tidetable start my-todo.json 7.0.1
tidetable done my-todo.json 7.0.1 --changelog "Added the Go SDK"

# Show all tasks / one dependency chain
tidetable list my-todo.json
tidetable deps my-todo.json 7.0.1
```

From a checkout without installing, `python -m tidetable ...` and
`python scripts/tidetable.py ...` behave identically.

### Using ralph-json.sh

`ralph/ralph-json.sh` forwards every argument to the CLI — same commands, same
semantics, no `jq` needed. It exists so ralph configs that call a shell script
keep working.

```bash
./ralph/ralph-json.sh ready my-todo.json --json
./ralph/ralph-json.sh start my-todo.json 7.0.1
./ralph/ralph-json.sh done my-todo.json 7.0.1
./ralph/ralph-json.sh list my-todo.json
./ralph/ralph-json.sh deps my-todo.json 7.0.1
```

## Integration with ZoidMatter

TideTable is designed to work as a built-in component for ZoidMatter projects.
When a project uses ZoidMatter, TideTable provides the structured task format
that ralph consumes.

### Setup

1. **Install the CLI** (the schema travels with it — you do not copy it around):
   ```bash
   pip install git+https://github.com/ClawfficeOrg/TideTable.git@v0.13.0
   ```
   Not `pip install tidetable`: that name on PyPI is an unrelated library.

2. **Create your first todo file**:
   ```bash
   cp examples/simple-project.json your-project/docs/todo-v1.json
   ```

3. **Install the Hermes skill** (optional, for AI-assisted task management):
   ```bash
   cp -r skills/tidetable ~/.hermes/skills/
   ```

4. **Point ralph at the JSON variant** in your `AGENTS.md` or ralph config:
   use `ralph-json.sh` (or `tidetable` directly) instead of `ralph.sh` for
   JSON todo files.

### Migration from Markdown

Automatic markdown → JSON conversion is not implemented, by decision: the hard
part of a migration is deciding what prose prerequisites actually meant, and a
parser would guess. Model the roadmap as JSON using the schema (see
`examples/simple-project.json`), then:

```bash
tidetable validate docs/todo-v7.json
```

The reverse direction is automated — render JSON as markdown for human review:

```bash
tidetable convert docs/todo-v7.json -o docs/todo-v7.md
```

### File Layout

A typical ZoidMatter project with TideTable:

```
your-project/
├── docs/
│   ├── todo-v7.json              # Current roadmap (JSON)
│   ├── todo-v7.md                # Rendered for humans (optional)
│   ├── plan.md                   # Architecture overview
│   ├── memory.md                 # Session log
│   └── learnings.md              # Technical discoveries
├── AGENTS.md                     # Agent instructions
└── skills/
    └── tidetable/
        └── SKILL.md              # Hermes skill
```

## Choosing Providers and Models

Each task names an agent tier; the tier resolves to a provider and model:

```bash
tidetable agents providers                               # presets on offer
tidetable agents use opencode-go                         # switch every tier at once
tidetable agents show                                    # current mapping + sources
tidetable agents set mid_dev_agent --model claude-sonnet-5
tidetable agents set pro_dev_agent --model claude-opus-5 --scope repo
tidetable agents unset mid_dev_agent --key model
tidetable agents path --scope repo                       # which file that writes
```

A preset is a whole tier table for one provider:

| Tier | `anthropic` | `opencode-go` |
|------|-------------|---------------|
| `basic_dev_agent` | `claude-haiku-4-5` | `glm-5.3-flash` |
| `mid_dev_agent` | `claude-sonnet-5` | `glm-5.3-flash` |
| `pro_dev_agent` | `claude-opus-5` | `deepseek-v4-pro` |
| `flagship` | `claude-fable-5-1` | `qwen3.8-max` |

Layers, last wins:

1. the built-in `anthropic` preset
2. `~/.config/tidetable/agents.json` (`--scope user`, the default)
3. `<repo>/.tidetable/agents.json` (`--scope repo`)
4. the todo file's `agent_config` (`--scope todo --todo <file>`)
5. a task's own `provider` / `model`

Within a scope, the preset it names applies first and its own `tiers` entries
override it — so `agents use opencode-go` followed by
`agents set mid_dev_agent --model glm-5.3-pro` leaves the other three tiers on
the preset.

Model choice is normally a property of the machine running the agents, not of
the roadmap, so the user scope is the right home for it. Use the repo or todo
scope when a project or a milestone genuinely needs to pin something; commit
`.tidetable/agents.json` when you want everyone on the project to inherit it.

Settings TideTable does not know about pass through untouched:

```bash
tidetable agents set pro_dev_agent --option effort=xhigh --option speed=fast
```

TideTable never calls a provider — it resolves the strings and puts them in
`--json` output for whatever dispatches your agents.

## Parallel Agents

`ready` is the command that makes parallel execution work. It returns every task
whose task **and** phase prerequisites are satisfied:

```bash
tidetable ready docs/todo-v7.json --json
```

```json
{
  "ready": [
    { "id": "7.0.1", "title": "Go client SDK", "parallel_group": "sdks",
      "agent": "mid_dev_agent", "provider": "anthropic", "model": "claude-sonnet-5" },
    { "id": "7.0.2", "title": "Ruby client SDK", "parallel_group": "sdks",
      "agent": "mid_dev_agent", "provider": "anthropic", "model": "claude-sonnet-5" }
  ],
  "in_progress": [],
  "blocked": [
    { "id": "7.1.1", "title": "Helm chart", "blocked_by": ["task 7.0.1", "phase 7.0"] }
  ]
}
```

A supervisor dispatches one worker per entry in `ready`, using the `provider`
and `model` each entry carries. Writes take a `<file>.lock` and land atomically,
so concurrent `start`/`done` calls do not lose each other's updates.

### Dispatch the disjoint set, not the ready set

`ready` says what is *runnable*. It does not say those tasks can run at the same
time — 7.0.1 and 7.0.2 may both be unblocked and both own `src/client.go`.
`--disjoint` filters to a set that is safe to dispatch together, using each
task's `touches`:

```bash
tidetable ready docs/todo-v7.json --disjoint --json
```

```json
{
  "ready": [ { "id": "7.0.1", "touches": ["packages/go/"] } ],
  "disjoint": true,
  "deferred": [ { "id": "7.0.2", "conflicts_with": ["7.0.1"] } ],
  "conflicts": [ { "a": "7.0.1", "b": "7.0.2", "paths": ["packages/go/ ~ packages/go/client.go"] } ]
}
```

Tasks already `in_progress` hold their paths too, so a worker joining a running
fleet does not collide with work in flight. Without `--disjoint` the overlaps
are still reported, as a warning.

### Claims and leases

Each worker calls `start` before touching code, under its own name:

```bash
TIDETABLE_OWNER=worker-3 tidetable start docs/todo-v7.json 7.0.1
```

That records `claimed_by`, `claimed_at`, and `lease_expires_at` on the task, and
those are enforced: a second worker's `start` on the same task fails, `next`
will not hand out a live claim, and `done` on someone else's claim needs
`--force`. Set the lease with `--lease MINUTES` or `TIDETABLE_LEASE_MINUTES`
(default 60) — long enough to cover your slowest task.

If a worker dies mid-task, its task stays `in_progress` until the lease lapses,
after which any worker may take it — `next` surfaces it first. `reset <id>`
returns it to `pending` immediately if you would rather not wait. A crashed
worker's `<file>.lock` is broken automatically once its process is confirmed
gone.

### Auditing a run

```bash
tidetable history docs/todo-v7.json --task 7.0.1
```

Every transition appends a line to `<file>.events.jsonl` with the owner and
timestamp, so a fleet that misbehaved overnight can be reconstructed. Disable
with `TIDETABLE_EVENTS=0`. A hub logs its own writes regardless, because its
stale-write check counts them.

## Serving the Hub

To test the Rust hub, use a separate registry and test credentials. Keep a
single hub in charge of each set of files. From the repository root, set
`TK_API_TOKEN` for legacy mode or supply an existing multi-user database and
its configuration, then run the following in one terminal.

```bash
cargo build --release --locked --manifest-path crates/tidetable-core/Cargo.toml
crates/tidetable-core/target/release/tidetable serve --registry deploy/registry.json --port 8471
```

Clients can use `tidetable --server http://127.0.0.1:8471 ready SLUG --json`
or `tidetable-tui --server http://127.0.0.1:8471 SLUG` with a matching
`TIDETABLE_TOKEN`. The Rust CLI also honors `TIDETABLE_SERVER` and `--local`.
Use `--tokens-db` and `--sessions-db` for nondefault SQLite paths. Access
grants live in `access.sqlite` beside the registry. The Rust library exposes
`hub::projection::project_once` for a separate PostgreSQL or SQLite projector.
Serving requests does not start a projector.

`tidetable serve` exposes the same DAG logic over HTTP for remote workers
and the read-only dashboard. It is the single writer: GET routes
(`ready`, `next`, `list`, `deps`, `history`, `look-queue`, `validate`, `parallel`, `conflicts`)
call the CLI functions and return the `--json` shapes, beside `sidebar`, `sessions` and `base`; POST routes (`start`, `done`,
`reset`, `status`, `add`, `add-phase`, `move`, `edit`, `look-defer`, `look-clear`) hold a server lock plus
`FileLock`, reload inside the lock, and enforce claim leases. `status` only retires a
task (`cancelled`/`moved`; 400 otherwise) and, like `look-defer` and `done`, answers 409
for another bound worker's live claim even with `force`. Only a Maintainer's
forced reset with a reason can recover it. Legacy unbound clients retain the
older force behavior for legacy claims during migration. `look-defer` also answers
422 for unmet prerequisites. `start` answers 409 for a task that is `done`,
`needs_human_look`, `cancelled` or `moved`. `look-clear` takes a
`reject` body flag (`tidetable look-clear SLUG ID --reject` over `--server`) to send the
task back to `pending` instead of `done`.

Every write to an existing task may carry a `base`, the event count from `GET /api/<slug>/base`
when the caller decided. If the task changed after it, the hub answers `409` with
`"conflict": true`, changes nothing and records the refusal (`tidetable conflicts SLUG`).
`reset` requires one (428 without). `tidetable --server` sends it for you; `--base N` overrides it.

`POST /api/<slug>/heartbeat` records agent
presence (repo, branch, task) with a 180s staleness horizon, one row per agent and
project, and
`GET /api/stream` replays the event log as SSE; a machine token needs the `read`
scope and sees only its own projects (403 when `?slugs=` names another). To resume,
send the last frame's `id` as `Last-Event-ID` or `?since=`; treat it as opaque.
`GET /api/projects` lists the
registry's slugs and names, filtered to the projects the presented machine
token may open. Use a personal or agent token from the dashboard’s
**Credentials** page. With `TK_MULTI_USER=1`, the hub refuses shared and
unbound credentials for project requests. In compatibility mode the shared
`TK_API_TOKEN` still opens everything and `tidetable mint-token SLUG` remains
available. See [migration](multi-user.md#replace-legacy-tokens). Postgres (`deploy/migrations/001_init.sql`)
is a read projection tailed by `tidetable/projector.py`, never a scheduler. A database made
before 0.13 also needs `deploy/migrations/002_sessions_key.sql`, applied by hand; the hub's
own `sessions.db` updates itself.

Put the hub behind `https://`. The CLI, `mint-token`, `register-project`, `run` and the TUI
warn when a token is about to go over plain `http://` to another machine. On a network you
trust (a VPN, a container network), `TIDETABLE_ALLOW_HTTP=1` turns the warning off.

```bash
TK_API_TOKEN=... tidetable serve --port 8471 --registry deploy/registry.json
curl -H "Authorization: Bearer $TIDETABLE_TOKEN" localhost:8471/api/tidetable/ready
```

## Terminal UI (`tidetable-tui`)

A ratatui front end for one todo file or one hub project: what is running, what is
ready, what is done, and the human-look checklist. It is a separate Rust binary in
`tui/`. The Python wheel ships only the launcher. The default binary delegates local
reads and actions to `tidetable-core` and hub operations to the HTTP API. The UI itself
writes only the review-tick sidecar `.tidetable/review-ticks.json`.

Run `tidetable-tui --local docs/todo.json` directly without installing Python.
To use the CLI fallback, build with
`cargo build --release --manifest-path tui/Cargo.toml --no-default-features`
and put `tidetable` on `PATH`.

**Local or hub?** One rule: a todo file path means local, a project slug means hub.

| You run | It reads and writes | Actions it can do |
| --- | --- | --- |
| `tidetable tui docs/todo.json` | that file, through the local Rust core by default | start, done, defer, clear, reject |
| `tidetable tui` | the local `todo*.json` search or file picker | same |
| `tidetable tui my-slug --server URL` (or `$TIDETABLE_SERVER`) | the hub project, with live updates on its event stream | start, done, defer, clear, reject |
| any of the above plus `--local` | forces local even when `$TIDETABLE_SERVER` is exported | local set |

Local TUI claims use `--owner`, then `$TIDETABLE_OWNER`, then `tui@<host>`.
On a hub with bound credentials, use the same credential to resume a task.
Copying its displayed owner does not transfer the claim.

In the list/detail view the divider drags with the mouse, or `[` and `]` nudge it. Under 110 columns the detail panel sits under the list instead of beside it.

Build and launch (Rust 1.88+):

```bash
cargo build --release --manifest-path tui/Cargo.toml
export PATH="$PWD/tui/target/release:$PATH"      # or: export TIDETABLE_TUI=/path/to/tidetable-tui
tidetable tui                                     # todo*.json from ., docs/, .tidetable/
tidetable tui -- docs/todo.json --read-only       # everything after -- goes to the binary
```

`tidetable tui [--mode auto|standard|side|bottom] [--tmux] [-- TUI_ARGS]` finds the
binary (`$TIDETABLE_TUI`, then `PATH`, then `tui/target/{release,debug}`) and prints the
build command if it is missing. `tidetable-tui` itself takes
`[TODO_FILE | SLUG] [--mode ...] [--palette NAME] [--read-only] [--owner NAME]
[--server URL] [--token TOKEN] [--local]`.

**Modes.** `auto` follows the pane shape: a tall narrow pane is `side`; a wide pane at
most 14 rows tall is `bottom` (a one-glance status strip); anything else is `standard`
(tabs, list and detail). The view reflows live on resize and keeps the selection.

**Views** (`1`-`4`, `Tab`): Now (claims with owner, age and lease state), Upcoming (ready
first, then blocked with the reason, grouped by phase), Done (latest with changelog), and
Review (needs-a-human-look items as a checklist; a count badge shows in every mode).

**Keys.** `j`/`k` or arrows move, `g`/`G` top and bottom, `Tab`/`Right` next view,
`h`/`Left`/`Shift-Tab` previous, `1`-`4` jump, `Space` tick a review criterion, `r`
refresh, `q` quit. Actions (confirm dialog, `Enter` runs, `Esc` cancels; the CLI's own
refusal text appears as a toast): on Upcoming `s` start; on Now `d` done (optional changelog) and `l` defer to a
human look (with a note); on Review `c` clear and `x` reject. `--read-only` removes the
action keys and their hints, and ticks last only for the session. The mouse selects rows and tabs and scrolls. Ticks are your
notes only; `c` is what clears an item. A tick goes away when its task leaves the queue or
its criterion is reworded. If an action has no answer yet, `q` says so and a second `q` quits.

**Hub.** `tidetable-tui --server URL SLUG` (or `$TIDETABLE_SERVER` and `$TIDETABLE_TOKEN`;
prefer the environment, since `--token` shows in process listings; `--local` ignores an
exported server, and so does an argument that is an existing file) reads the same routes as `tidetable --server`, plus
`GET /api/<slug>/look-queue`. The slug resolves in this order: the positional argument,
`$TIDETABLE_PROJECT`, a `slug` key in the nearest `.tidetable/config.json`, then a picker
over `GET /api/projects` (j/k, Enter; an empty list says what to do). It never reads git
remotes. It refreshes on the hub's `/api/stream` events, else polls
every 2 s, and the footer shows `✓ live` or `· polling`. If the hub drops, the last data
stays on screen dimmed with `⊘ offline · retry Ns · data Nm old`, and retries back off
2, 4, 8, 16, 30 s. A 401 or 403 does not retry: the footer says
`token rejected · set $TIDETABLE_TOKEN` or `no access to this project · ask for a scoped
token`. In-progress rows show the owner, claim age and `lease … left`. The token only
travels in the `Authorization` header and is never shown, logged or stored. Local mode
refreshes when the todo or its `.events.jsonl` changes, else every 5 s.

**Palettes.** `--palette NAME` or `$TIDETABLE_PALETTE`: `biolume` (default), `deep-tide`,
`sea-glass`, `phosphor`, `boiled`, vendored from clawffice-design. Colour depth falls
back from truecolor to 256 to monochrome; `NO_COLOR` or `TERM=dumb` gives monochrome, where
state is still an icon plus a word. `NO_COLOR` and `TIDETABLE_REDUCE_MOTION=1` also turn off
the one animation (a 600 ms tachyonfx colour fade on the row whose status just changed).

**tmux.** Inside tmux, `tidetable tui --tmux --mode side` runs
`tmux split-window -h -l 40 tidetable-tui --mode side`, and `--mode bottom` runs
`split-window -v -l 10`. Without `--mode`, `--tmux` means side. Outside tmux it runs in place.

**Not visually verified.** The tests drive the UI headlessly (ratatui `TestBackend`:
layout, text, keys, hit-testing, states). GPU/terminal pixels were not captured, so a
person should look at: colours of each palette on a real terminal (contrast of dim text and
of the selected row), the 600 ms pulse timing, the dimmed offline look, reflow when a tmux
pane is resized between side, standard and bottom, the clock-crab header on a tall pane,
and the confirm dialog placement near the selected row.

## Harness Sidebars

`tidetable sidebar <file>` emits one budgeted payload every harness panel
renders: **current** (in-progress with owner, claim age, goal, touches),
**concurrent** (the disjoint set, safe to fan out), **upcoming** (deferred
plus blocked with reasons), then the **current-phase tree** and the
**overall** phase tree. `--width` truncates lines, `--height` caps rows;
sections that do not fit report `more` counts. Touches are basenamed so no
absolute path leaks into a shared sidebar. Thin adapters under
`integrations/` reuse the CLI or hub for scheduling:

| Harness | Path | Mechanism |
|---------|------|-----------|
| Codex desktop | [integrations/codex/](../integrations/codex/README.md) | Ask Codex to open the TideTable panel in the right sidebar. Uses a local todo and the CLI for changes. Run `tidetable integrations install codex` for setup commands. |
| OpenCode | `integrations/opencode/` | TUI plugin, `sidebar_content` slot |
| Pi | `integrations/pi/` | Extension panel + `/tk-sidebar`; also loads under oh-my-pi `omp` |
| OpenChamber | `integrations/openchamber/` | Rail panel over the serve API, task attach |
| Paseo | `integrations/paseo/` | Paseo ≥ 0.11 plugin: sidebar header item + screen + workspace panel (React Native), typed server RPC; `paseo plugin install integrations/paseo` |

```bash
tidetable sidebar docs/todo-v7.json --width 80 --height 40
TIDETABLE_TODO=docs/todo-v7.json tidetable sidebar --json
```

## Unattended Runs (TTRun)

The Python supervisor resolves the Rust executable once when a run starts.
See [core selection](tkrun.md#choosing-the-core) for the lookup order and
Python fallback. All three command names share the same config and state.

`tidetable run <file>` (`tkrun run` and `overnight run` remain aliases) works through a
todo file unattended, one task at a time (or `--jobs N` at once), inside a **git
worktree** on a throwaway branch `tkrun/<date>`. Your own checkout is never edited, and the
branch is never merged or tagged, and pushed only if the config sets `push`. You
review it in the morning. Per
task: claim, run the tier's agent headless, run *your* gate commands, read-only
review, commit, `done`. Usage limits are slept through; failures park as stashes;
two consecutive failures end the run.

```bash
tidetable init docs/todo-v7.json             # infer a gate, write .tidetable/tkrun.json
tidetable run  docs/todo-v7.json --dry-run   # routing, gate, command, prompt
tidetable run  docs/todo-v7.json --hours 8   # go
tidetable stop docs/todo-v7.json             # cooperative: after the current task
tidetable kill docs/todo-v7.json             # hard stop: KILL sentinel + tree-kill now
```

Repo specifics (gate commands, prompt rules, `deny_edit` globs, `siblings`) live
in `<repo>/.tidetable/tkrun.json`, never in code. A provider that only
answers inside a reserved window goes under `lanes`: the runner reads
reservations, uses the lane while more than `margin_minutes` remain, and
otherwise routes the task to `fallback`. See `docs/tkrun.md`.

## CI/CD Integration

### Pre-commit Hook

```bash
#!/bin/bash
# .git/hooks/pre-commit

# Validate any changed todo JSON files
for file in $(git diff --cached --name-only | grep '\.json$'); do
    if grep -q '"schema_version"' "$file" 2>/dev/null; then
        tidetable validate "$file" || exit 1
    fi
done
```

### GitHub Actions

```yaml
# .github/workflows/validate-todos.yml
name: Validate Todo Files
on: [push, pull_request]
jobs:
  validate:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: pip install git+https://github.com/ClawfficeOrg/TideTable.git@v0.13.0
      - name: Validate todo JSON files
        run: |
          for f in docs/todo*.json; do
            [ -f "$f" ] && tidetable validate "$f"
          done
```

`validate` exits non-zero on dangling prerequisites, cycles (between tasks, phases or both), duplicate IDs, and
task IDs that disagree with their phase — the failures that make a roadmap
silently unrunnable.

## Advanced Usage

### Dependency Graph Analysis

```bash
# What a task waits on and what it unblocks
tidetable deps my-todo.json 7.0.1 --json

# Which parallel-group members are runnable right now
tidetable parallel my-todo.json
```

### Adding Tasks Programmatically

```bash
tidetable add my-todo.json --phase 7.1 \
  --title "Add logging" \
  --goal "Emit structured logs with level filtering." \
  --prereq 7.0.1 --prereq 7.0.2 \
  --complexity High --agent pro_dev_agent \
  --parallel-group observability \
  --touches src/log.rs \
  --success "Logs include level and timestamp" \
  --planned-start 2026-12-28 --estimate 1h30m --due 2026-12-30T17:00
```

The new ID is the phase's highest sequence number plus one. Unknown
prerequisites are rejected rather than written.

### Inserting and moving tasks

```bash
tidetable add my-todo.json --after 7.1.3 --title "Review results"
tidetable add my-todo.json --phase 7.1 --position first --title "Prepare input"
tidetable move my-todo.json 7.1.4 --before 7.1.2
tidetable move my-todo.json 7.1.4 --next
```

Send one of `before` or `after` (task ID), `position` (`first` or `last`),
or `next` (boolean) with `POST /api/<slug>/add` or `POST /api/<slug>/move`.
Both use the same management permission as editing. For a move include
`task` and the observed event count as `base` to detect stale task writes.
The result includes `phase`, `task`, zero-based `from_index` and `index`, and
an optional dependency warning. Refresh the list after a write. Keep the
returned array order when displaying tasks.

An explicit placement sets `task_order` to `array` within one phase, starting
from numeric ID order. Moves keep the phase and ID. For adds, an anchor
selects its phase. Without a phase, `next` uses the first runnable pending
task and fails if there is none. With a phase it searches there and falls
back to appending. The scheduler still checks dependencies and claims.

### Editing a Task

```bash
tidetable edit my-todo.json 7.1.1 \
  --title "Add structured logging" \
  --success "Logs include level and timestamp" \
  --tests "cargo test --quiet"
tidetable edit my-todo.json 7.1.1 --clear-parallel-group
```

Only the fields named on the command line change; status and claims are never
touched, and `updated_at` moves. List flags (`--prereq`, `--touches`,
`--success`) replace the whole list, and `--clear-touches`, `--clear-success`,
`--clear-prereq`, `--clear-tests`, `--clear-parallel-group`, `--clear-planned-start`,
`--clear-estimate`, `--clear-due`, `--clear-started`, `--clear-completed` empty or remove one.
A dangling prerequisite, a self-prerequisite or a cycle is refused and nothing
is written. The edit is recorded as one `edit` event carrying the changed field
names. Over HTTP: `POST /api/<slug>/edit` with `task` plus the same field names;
a JSON `null` clears a list or an optional scalar.

### Adding Phases

```bash
tidetable add-phase my-todo.json --phase 7.2 \
  --title "Hardening" \
  --goal "Polish, docs, and release prep." \
  --prereq 7.1 --after 7.1
```

New phase IDs must match `MAJOR.MINOR` and must not already exist.
`--prereq` takes phase IDs (repeatable; every one must already exist), and
`--after`/`--before` pins the position (mutually exclusive, default: append).
The new phase starts empty — `add` tasks into it, and the phase prerequisite
immediately gates them: no scheduling change was needed, `blockers_for`
already applies it. Over HTTP: `POST /api/<slug>/add-phase`.

### Batch Status Updates

```bash
for id in 7.0.1 7.0.2 7.0.3; do
  tidetable done my-todo.json "$id"
done
```
