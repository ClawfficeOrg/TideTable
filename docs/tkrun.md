# TTRun

**TTRun.** `tidetable run <todo.json>` (`tkrun run` and `overnight run` remain aliases)
works through a todo file unattended, one task at a time (or `--jobs N` at once), inside a **git
worktree** on a throwaway branch `tkrun/<date>` cut from the base branch.
Your own checkout is never edited (dirty, on another branch, open in an editor:
all fine), and the branch is never merged: you review and merge it in the
morning. It commits, but never tags or touches the base branch, and it pushes the run
branch only if you set `push`.

## Choosing the core

Use `tidetable run` (short form `tt run`). The supervisor runs in Python and
delegates roadmap commands to one backend for the whole run. Use
`tidetable run docs/todo.json --dry-run` to see which it selected.

1. Set `TIDETABLE_RUST` to an absolute path to use a specific Rust build,
   or to `python` to use the supervisor's own Python interpreter.
2. With no override, a source checkout checks `crates/tidetable-core/target/release`
   and then `target/debug` for `tidetable` (`tidetable.exe` on Windows).
   Build it with `cargo build --locked --release --manifest-path crates/tidetable-core/Cargo.toml`.
3. With no build, including a normal wheel installation, the runner uses
   `sys.executable -m tidetable`. It never searches `PATH` for a core executable.

An invalid override or a binary missing the `(rust)` version marker stops
startup. A failed command is never replayed through the other backend.
Local runs pass `--local`. Hub runs pass `--server` with the project slug
and supply the token through the child environment.
Give each independent hub runner a separate credential. A bound credential
selects the same worker across restarts, regardless of the displayed owner.
Jobs sharing a runner credential share that worker identity.

## Any repo, three steps

```bash
tidetable init docs/todo.json            # writes .tidetable/tkrun.json
tidetable run  docs/todo.json --dry-run  # routing, gate, command, prompt; changes nothing
tidetable run  docs/todo.json --hours 8  # go (commit todo.json changes first)
```

`init` infers a gate from `Cargo.toml`, `package.json`, `pyproject.toml` or
`go.mod`. With no config file at all the same inference applies. Stop early
with `tidetable stop docs/todo.json` (after the current task), or
`tidetable kill docs/todo.json` to hard-stop now (sentinel plus a
process-tree signal; see below). Keep the PC awake; a sleeping machine ends the
run.

## Per task

1. Claim the first ready pending task (`start --owner tkrun-<date> --lease`).
2. Run the agent its tier resolves to (`tidetable agents show`):
   `anthropic` → `claude -p`, `opencode-go` → `opencode run`, anything else via
   `agent_commands`. No skip-permissions flag: the shell allow/deny lists below
   are passed to claude, and written to a temporary `opencode.json` for opencode.
3. The **runner** runs your gate commands. It does not trust the agent's report.
4. A task reported DONE gets one read-only **task review** of its diff against
   the success criteria (optional, on by default). Only PASS closes it.
   When the last task of a phase closes, an optional **phase review** (off by
   default) looks at the phase as a whole against the phase goal. It uses its
   own model, so a cheap model can review each task and a stronger one each
   phase, or the reverse. A phase FAIL leaves the tasks closed, logs
   `PHASE REVIEW FAIL <phase>: <reasons>`, and with `on_fail: "stop"` ends the
   run there.
5. Outcome:

   | Outcome | When | Result |
   |---|---|---|
   | done | DONE, gate passed, required files changed, review PASS | `done --changelog`, commit `<id>: <summary>` |
   | partial | PARTIAL, review FAIL/not run, required file missing | commit `wip(<id>)`, task stays `in_progress` for you |
   | failed | FAILED, no result line, timeout, gate failed, DONE with no changes | work stashed (`tkrun <date> <id> failed`), task back to pending |
   | skipped | needs a human and changed nothing; provider out of quota | task back to pending or never claimed |

   An error after the claim (a repo that tracks its own `opencode.json`, an
   unwritable `--events` path, a failed stash or commit) aborts the run, but
   first resets the task to pending (`RELEASED <id>` in the log). Its uncommitted
   work stays in the worktree. On a hub the runner commits before it sends
   `done` or `look-defer`, so the hub never says done for work that was not
   committed; locally `done` goes first, because the todo change belongs in the
   task's commit.

## Running one task

`--task ID` (repeatable) runs only the named tasks, which must be pending and
ready (their prerequisites done). The run ends when none of them is left, so
`run todo.json --task 1.6.1` runs exactly 1.6.1. It composes with `--jobs`.

## Running tasks in parallel

`--jobs N` (or `parallel.jobs` in the config) runs up to N tasks at once. Each
gets its own worktree and branch (`tkrun/<date>-<id>`) cut from the run
branch, and is merged back with `--no-ff` as it finishes, one at a time. The
local todo file is only written in the run worktree. In hub mode, the hub
owns the roadmap and verifies each worker's claims.

On a multi-user hub, give each job a distinct read/write credential for
the project. For example, with `--jobs 3`, put the first credential in
`TIDETABLE_TOKEN` and supply the other two as a JSON array of strings in
`TKRUN_WORKER_TOKENS`. Inject both variables through your secret manager.
The runner checks the worker identities before dispatch. If you have one
credential, use `--jobs 1`. Changing `--owner` cannot create another worker.
See [client access and parallel jobs](multi-user.md#client-access-and-parallel-jobs).

- A task runs next to others only if it declares `touches` and none of its
  paths overlaps with a running task's, by the rule of `ready --disjoint`. A
  task with no `touches` is exclusive: it waits for the running ones to drain,
  and nothing starts behind it.
- A merge conflict leaves the job branch and worktree in place, puts the task
  back to pending, and counts as a failure.
- A rerun on the same day never touches a job worktree or branch that is already
  there. It logs `KEEP <id>` with where the earlier work is and uses the next free
  name (`tkrun/<date>-<id>-2`). Remove the old one yourself when you are done:
  `git worktree remove <path>`, then `git branch -D <branch>`.
- **Do not share one `CARGO_TARGET_DIR` between worktrees of the same crate.**
  Cargo can reuse another worktree's compiled workspace crates, so an agent gets
  compile errors about fields and functions that are not in its own source
  (and a gate can pass on code that is not the code in front of it). The
  default, a `target/` per worktree, costs a first full build per job but is
  correct. `parallel.job_env` is for variables that are genuinely safe to share.
- A job that crashes (an exception, not a failed gate) keeps its worktree and
  branch, logged as `KEEP <id>`, so its uncommitted work is not lost.
- `--follow` output is prefixed with the task id.
- Not supported together with `siblings` yet.

The deadline only stops new tasks from *starting*: a task already running is
never cut short by it, only by `limits.task_minutes` (default 120).

Each task is tried once per run; two failures in a row end the run. Usage
limits (429, "resets 3am", `limit reached|<epoch>`) are slept through, then the
agent is told to continue its partial work; a reset past the deadline ends that
provider's tasks for the night.

Human-check rule: a criterion counts only if a test proves it or it is a
mechanical fact. Criteria matching `human_check_pattern` (visual words by
default) are flagged in the prompt; expect those tasks to end PARTIAL.

## `.tidetable/tkrun.json`

All keys optional; unknown keys are an error.

| Key | Meaning |
|---|---|
| `base_branch`, `branch_prefix` | `main`, `tkrun` (`--base` overrides the base per run) |
| `worktree_dir` | where the worktree goes (default `<repo>-tkrun-<date>`, beside the repo) |
| `project` | one line naming the repo, used in the prompt |
| `prompt_prefix` | text prepended to every prompt (e.g. a terse-output mode) |
| `rules` | extra hard rules appended to the prompt |
| `extra_paths` | paths besides the task's `touches` the agent may edit |
| `shell_allow`, `shell_deny` | added to the built-in read-only-git allow and no-commit/no-state deny lists |
| `deny_edit` | globs the agent must never edit (generated files) |
| `external_read` | directories outside the repo the agent may read (`~` and env vars expand). Skill directories (`~/.agents/skills`, `~/.config/opencode/skills`, `~/.claude/skills`, `<repo>/.opencode/skills`) are always readable and need not be listed |
| `gate` | steps, below |
| `required_changed` | a DONE that did not change these (e.g. `CHANGELOG.md`) becomes PARTIAL |
| `siblings` | `[{path, scope[]}]` other repos a task may change. Each gets its own worktree `<name>-tkrun-<date>` on the same branch name, cut from the branch it is on. In config strings `{sibling:PATH}` is that worktree and `{sibling_home:PATH}` the real checkout (for prebuilt tools) |
| `review` | `{enabled, model, phase: {enabled, model, on_fail}}`. `enabled`/`model` are the per-task review (default Opus, `provider/model`). `phase` is the optional end-of-phase review: off by default, `model` defaults to the task reviewer, `on_fail` is `continue` (default) or `stop`. Flags: `--task-review-model`, `--no-task-review`, `--phase-review-model` (also enables it), `--no-phase-review`; `--review-model` and `--no-review` are the older names for the task review |
| `parallel` | `{jobs, job_env}`: concurrent tasks (default 1) and extra env for every agent and gate process, see "Running tasks in parallel" |
| `limits` | `task_minutes` 120, `gate_minutes` 45, `max_consecutive_failures` 2, `lease_minutes` 480 |
| `agent_commands` | `{provider: {cmd: [... "{model}" "{prompt}"], stdin: bool, opencode_permissions: bool}}` for other CLIs. Set `opencode_permissions` when the command is really `opencode run`: the runner then writes its shell allow/deny lists to a temporary `opencode.json` for the call. Without it the user's own opencode config decides what the agent may run |
| `opencode_extra` | merged over the generated `opencode.json`. The generated file only restricts bash and edit; MCP servers from your global opencode config stay reachable, so disable the ones an agent should not use, e.g. `{"mcp": {"blender": {"enabled": false}}}` |
| `adjudicator` | `{enabled, min_confidence, timeout_seconds, endpoint_env, key_env, model_env, instructions, criteria}`. With `enabled`, a command on neither the allow nor the deny list goes to a decision model (clef on a Jev endpoint); see below and `docs/permissions.md`. Credentials are env-only. `--adjudicate`/`--no-adjudicate` overrides `enabled` per run |
| `push` | `true` pushes the run branch (never the base branch) to `origin` when the run ends, also when it is stopped or aborts. Default `false`; the agent itself is never allowed to push |
| `repair` | the cleanup crew: `{"enabled": true, "attempts": 2, "model": ""}`. When a task's gate fails, a repair agent gets the gate output and the working tree and fixes it in place (any file, not only the task's), then the gate re-runs. The same crew takes a task whose agent reported FAILED, timed out, printed no result line, or said DONE with nothing changed, and finishes it from the partial work; after `attempts` failed repairs the task is parked as before. `model` is `provider/model`, empty = the task's own agent (set a stronger one here). Only failures that survive repair count toward `max_consecutive_failures` |
| `merge_resolve` | map of repo-relative path → regenerate command (list). When a parallel job's merge conflicts only in these paths, the runner keeps the run branch's copy, runs the command in the run worktree, and commits the merge. Default `{"Cargo.lock": ["cargo", "update", "--workspace"]}`; any other conflicted path still fails the job and keeps its branch |
| `agent_env_drop` | extra environment variable names (fnmatch patterns) to hide from the agent. The runner's own `TIDETABLE_TOKEN`, `TIDETABLE_SERVER`, `TASKERKEEPER_TOKEN` and `TK_API_TOKEN`, the decision-model variables (`TIDETABLE_DECISION_*` and the `adjudicator.*_env` names) and the lanes' variables are always hidden, from gate steps too; see Leased lanes for the one exception |
| `human_check_pattern`, `human_check_exempt` | regexes for criteria that need a person |

Gate step: `{name, cmd[], cwd, repo, when_changed[], append_changed, exclude[], fail_output_regex}`.
`repo` is `"."` or a sibling `path`; `when_changed` skips the step unless one
of that repo's changed files matches; `when_repo_changed` runs it only if that
repo (`"."` or a sibling path) has any change; `append_changed` appends the matching
changed files to `cmd` (e.g. `rustfmt --check` on touched `.rs`);
`fail_output_regex` fails a zero-exit step whose output matches.

Examples: this repo's `.tidetable/tkrun.json` equivalent for a Rust app
with a vendored sibling lives in Zoid's `examples/specttyr`.

## Files and safety

- Log: `.tkrun/log.md`; transcripts and gate output: `.tkrun/<date>/`;
  STOP and KILL sentinels and the pid file in `.tkrun/`. The runner adds
  `.tkrun/` and `opencode.json` to `.git/info/exclude`. A pre-0.11 checkout's
  `.overnight/` is read as a fallback (see below).
- Refuses to start with uncommitted changes to the todo file (the worktree has
  the committed copy), a worktree path already used by another branch, or while
  another run is alive. Each agent call re-checks that the worktree is still on
  the run branch and that the base branch did not move. A second run the same
  day resumes the existing worktree and branch.
- Build output is per worktree: the first gate in a fresh worktree compiles from
  scratch. Repos needing submodules or untracked setup must prepare that
  themselves.
- `stop` is cooperative: it writes the `STOP` sentinel, noticed between
  tasks, so the current one finishes. `kill` is the hard stop: it writes
  `KILL` *and* tree-kills the runner PID, so a mid-task agent subprocess dies
  too. It signals the PID only if its start time matches the one the runner
  recorded in `pid.start`. If it cannot confirm that, it leaves the process
  alone and exits 1; a live runner still halts at its next check. Once the
  runner itself is dead, `kill` cannot find agents it left behind. Task claims are left to expire on their own.
- An opencode agent is denied only what must never happen: `git push`/`git tag`,
  `tidetable start|done|reset|status`, and commands that dump the environment or
  `.env` files. Local git (commit, checkout, stash) is allowed, because opencode
  2.x removes the shell tool for the rest of the session after a single rejected
  command, so denying natural commands would silently cripple the agent. If an
  agent commits, the runner soft-resets to where the task began and commits the
  work itself, so the gate and the diff still see it.
- With `adjudicator.enabled` the runner also starts a loopback decision service
  and gives the agent only its `host:port` (via `TIDETABLE_ADJUDICATOR_HOST`/
  `_PORT`, or a `.tkrun/adjudicator.json` discovery file in the worktree).
  The generated `opencode.json` registers `integrations/opencode/tk-adjudicator.ts`,
  which asks the service in the `execute.before` hook and blocks on a non-allow
  answer. Every verdict goes to `.tkrun/<date>/adjudicator.jsonl`. It fails
  closed: a missing endpoint/key/model, a network error or a low-confidence
  verdict all deny. Credentials never reach the agent. With the adjudicator
  **off** there is no unattended decision-maker, so a gray-zone command is
  prompted to the person instead: opencode uses `bash: "*": "ask"` and
  `claude -p` uses the asking permission mode. See `docs/permissions.md`.
- A `STOP` or `KILL` file already on disk when a run starts is left over from an
  earlier run: the runner removes it and says so, rather than ending the new run
  before its first task.
- After a hard kill, or Ctrl-C, the task stays `in_progress` with uncommitted
  changes in the worktree; `tidetable reset` it there and inspect `git status`.
  Any other abort releases the claim itself (see Per task).
- An agent or gate command that hits its time limit is tree-killed, and the
  runner waits on the process, not on its output pipe. A daemon it started that
  still holds stdout (a build server, a detached MCP server) can no longer hang
  the run: the pipes get a few seconds to drain, and the transcript notes that
  something still held them.
- The decision service answers each hook on its own; a malformed request or
  verdict is a deny, never the end of the service.

## Morning

Read `.tkrun/log.md` (in your own checkout); `git log --stat <base>..tkrun/<date>`; for each
`wip(<id>)` check the listed criteria then `tidetable done`; look at
`git stash list` for failed attempts; then merge or cherry-pick, and clean up
with `git worktree remove <path>` and `git branch -d tkrun/<date>`.

## Command aliases and existing runs

The Python package installs `tt` as an alias for `tidetable`. Both accept
`init`, `run`, `stop`, `kill` and `adjudicate` directly. Existing runs and
configuration stay in place.

- `tidetable tkrun ...` and `tidetable overnight ...` still accept all five runner verbs.
- `import tidetable.overnight` is the same module object as `tidetable.tkrun`,
  so `isinstance`/monkeypatching against either name affects both.
- `TKRUN_*` environment variables fall back to `OVERNIGHT_*`
  (`claude`/`opencode` binaries, `RATE_MARGIN_SEC`, per-tier `MODEL_<TIER>`).
- A config at `<repo>/.tidetable/overnight.json` is read when there is no
  `tkrun.json`; the `.overnight/` run directory (log, sentinels, pid) is used
  when `.tkrun/` is absent, so a run started under the old name is still
  controllable with `stop`/`kill`.
- The agent result markers `TKRUN_RESULT:`/`TKRUN_SUMMARY:` are preferred, and
  the parser still accepts `OVERNIGHT_RESULT:`/`OVERNIGHT_SUMMARY:`.

Existing runs use `.tidetable/tkrun.json`, `.tkrun/`, branch `tkrun/<date>`, worktree
`<repo>-tkrun-<date>`, owner `tkrun-<date>`.

## Known risks

- Agents are not sandboxed beyond the tool allowlists. The shell lists are
  checked per sub-command (see `docs/permissions.md`), but build/test commands
  run code the agent wrote: treat the branch as untrusted until reviewed.
- opencode's `--auto` approves everything not explicitly denied (edits
  anywhere in the repo, web fetches). A leftover `opencode.json` after a hard
  kill also restricts your interactive opencode there; delete it.
- On Windows an npm-installed `opencode` is a `.cmd` shim, where a multi-line
  prompt argument may be mangled; use a real binary or an `agent_commands`
  entry that reads stdin.
- The Claude CLI flags were verified only against a stub. Run `--dry-run`,
  then a short real run (`--hours 0 --minutes 20`) before trusting a long one.

## Leased lanes (`lanes`)

A provider that only answers inside a reserved window (for example SingularityAPI lanes)
goes under `lanes` in `.tidetable/tkrun.json`, and a tier points at it with
`tidetable agents set <tier> --provider singularity --model <id>`:

```json
"lanes": {"singularity": {"margin_minutes": 20, "fallback": "opencode-go/muse-spark-1.3-contributor"}}
```

The runner only reads `GET /reservations?status=all`; it never books, and it merges back-to-back
hours into one window. Before each task it uses the lane when more than `margin_minutes` remain,
otherwise it routes that task to `fallback` (a missing key, a network error or no reservation also
mean fallback). A task already running when the lease ends is not interrupted. Keys come only from
the environment, so run under `infisical run`: `reservation_key_env`, `endpoint_env`, `key_env`
(defaults are the `SINGULARITY_*` names). The generated `opencode.json` holds `{env:...}`
references, never values. All three variables are stripped from agents and gate steps, except that
a call to the lane itself keeps its `endpoint_env` and `key_env`: opencode has to resolve them, so
that agent can see that key. `model_options` default to `{"reasoning_effort": "none"}`.
One task runs at a time, so a lane's second request slot is unused.
