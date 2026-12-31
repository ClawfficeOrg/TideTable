# Multi-user hub policy

The dashboard supports Authentik and Tidepool sign-in, project reads, invitations,
team membership and role administration. Viewer, Developer and Maintainer all
grant dashboard reads. CLI credentials can also grant writes subject to the
current role. Both hubs enforce the project route matrix below and bind
claims to verified workers. The shared HTTP tests cover role changes,
credential revocation, stream filtering, claim conflicts and audit identity.

## Project data and subscriptions

Each HTTP method and route template needs an explicit entry in
[`ROUTE_POLICY`](../tidetable/access.py). A missing entry denies access.
The [contract fixture](../tests/fixtures/permissions.json) and
[authorization tests](../tests/test_authorization.py) cover all routes and
roles. Project reads, including history and sessions, require access before
the hub opens the project file. The dashboard uses those same HTTP reads.
The optional database projection contains all projects and must stay private.

Discovery with no grants returns an empty list. A stream request without
readable projects, or with even one unauthorized slug, returns 403. Otherwise
the subscription starts with the requested projects or all currently readable
ones. The hub checks grants on every poll, including idle polls, and before
each replayed or live event. Losing any subscribed project ends the stream
because its cursor covers the whole set. Reconnect for a fresh subscription
after membership changes. Dashboard proofs also expire independently.

## Client access and parallel jobs

Use an individual read/write credential in TIDETABLE_TOKEN. The hub reports
the principal, effective project roles, worker and available actions in the
access field of list and sidebar responses. Older servers can omit it. The
hub rechecks each request, including after a change of role. Keep the same
credential across start and done. Changing the owner label does not transfer
a claim. On a conflict, check the active worker and lease before retrying.

For parallel TKRun jobs, supply TKRUN_WORKER_TOKENS as a JSON array of
additional credentials for the same project, one per extra slot. For two
jobs this means one primary token and one extra. Supply these via a secret
manager. TKRun verifies distinct workers before starting, keeps a slot's
credential through cleanup and strips the array from subprocess environments.
Use a single job if only one bound credential is available.

## Run the dashboard

Use a separate HTTPS hostname for the dashboard. Keep the machine API hostname
pointed at the core. Configure at least one connector in the root `.env` using
[.env.example](../.env.example) as a template.

### Authentik

Configure a confidential OAuth2/OIDC provider with a signing key, authorization
code flow, PKCE and the openid, profile and email scopes. Register the exact
redirect URI `https://dashboard.example.com/api/auth/callback/authentik` with
your own host. Set `AUTHENTIK_CLIENT_ID`, `AUTHENTIK_CLIENT_SECRET` and the
application issuer `AUTHENTIK_ISSUER` with its trailing slash. The discovery
document must be at `.well-known/openid-configuration` relative to that issuer.

### Tidepool

Set `TK_TIDEPOOL_URL=https://pool.example.com` to the trusted pool API origin
without a trailing slash. Leave it empty to hide the connector. You can run
Tidepool alone by leaving the Authentik settings empty.

**Sign in with Tidepool** accepts the existing operator email and password.
The dashboard forwards them over HTTPS to the configured pool’s
`POST /v1/pool/login`. It checks `GET /v1/pool/me` at login and on subsequent
authenticated requests. Complete any mandatory password change in Tidepool
first. The password is never saved. Better Auth sets a dashboard session
cookie and the dashboard stores the pool token encrypted per session. Sign-out
attempts `POST /v1/pool/logout` and ends the local session even if the pool
is unreachable. A pool outage blocks Tidepool-backed access.

This is credential-based login. An existing Tidepool browser session does
not automatically sign you in. Tidepool organization roles confer no hub
privileges. Authentik and Tidepool produce distinct account IDs even if
the same person uses the same email for both.

### Deployment and first administrator

1. Set `TK_DASHBOARD_HOST` and generate independent random values for
   `BETTER_AUTH_SECRET` and `TK_DASHBOARD_KEY` (run
   `python -c "import secrets; print(secrets.token_hex(32))"` twice).
   Keep the core administrator bearer separate. Do not commit secrets.
2. On the [self-hosted hub](../README.md#self-hosting-the-hub) run
   `docker compose --profile dashboard up -d --build`. Protect and back up
   the dashboard-auth volume and `projects/access.sqlite` with the services stopped.
3. Sign in and expand your name to copy your account ID. Verify the intended
   administrator’s ID, set `TK_BOOTSTRAP_ADMIN` to that value in `.env` and run
   `docker compose up -d --force-recreate core`. Only that account can open
   **Access** and select **Become administrator**. After setup remove the
   bootstrap value and recreate the core. The hub refuses to disable or
   demote the last active admin.
4. Invite people by their dashboard account ID. Invitations are in-app.
   Recipients sign in with that same connector and open **Access** to accept.
   Assign roles directly or to a team. Removing a member removes inherited
   access and preserves independent grants. Disabling an account blocks reads
   and removes admin privileges. Reinviting it restores existing memberships
   after acceptance. Grant yourself a project role to read its tasks.

The core imports `TK_DASHBOARD_READERS` once on first use as direct Viewer
grants. Subsequent edits use **Access**. The panel displays the latest 50
audit records. The database retains earlier entries. Each change and its
actor, target, project where applicable and details commit together.

Account IDs are SHA-256 hex digests of UTF-8 JSON arrays without whitespace.
Authentik uses `[issuer,subject]`. Tidepool uses
`["tidepool:"+origin,organizationId,operatorId]`. The proxy signs the request
target and a short-lived assertion. Administration writes also bind the body
and a unique nonce. Active streams check grants before delivering new events
and reconnect to renew proof roughly every 30 seconds. Signing out of the
dashboard does not end an upstream Authentik SSO session.

For local tests use Node 24.22.1 or newer in `web/`. Run `npm ci`, `npm test`,
`npm run build` and `npx svelte-check`. Set `TEST_DASHBOARD_BUILD=1` and
rerun `npm test` to exercise the built HTTP server. Both modes simulate Authentik and the Tidepool operator API.

## Personal and service credentials

Open **Credentials** from a signed-in dashboard session. Select one or more
projects and an expiry of 1–365 days. New credentials default to read access
for 90 days. **Allow writes** requires a write-capable role on every selected
project. Copy the token immediately to the client’s secret store and supply it
to the CLI as `TIDETABLE_TOKEN`. Use the core HTTPS address as
`TIDETABLE_SERVER`. Keep tokens out of commands, logs and source control.

Admins can select **Grant agent access** to assign an Agent role to a named
service in one project. Reuse that name for the same service across projects.
Select the service under **Issue for**. A service identity is separate from
the administrator who created it. Remove individual grants under **Access**.
Revoke old credentials before reassigning a service name or restoring grants.

People manage their own tokens. Admins may revoke any credential and rotate
agent credentials. They cannot issue or rotate another person’s tokens.
Rotation replaces the old secret immediately and keeps its principal, projects
and scopes. The replacement is a new worker. Finish or release active claims
before rotating when possible. The new expiry runs from rotation. Issue a separate credential
first if clients need a cutover window. The database stores only hashes and
public identifiers. Use the public prefix to identify a token in the inventory
and audit log. Back up `tokens.db` and `access.sqlite` together with the hub stopped.

Every request checks expiry, revocation and current direct and team grants.
A token never adds privileges to a role. Removing a grant stops access to that
project, including a running event stream. Restoring a role may restore an
unexpired token’s access. Revoke it for permanent removal. Dashboard credential
management requires a signed session, including for users with CLI write scope.

## Replace legacy tokens

1. Leave `TK_MULTI_USER=0` while migrating. Complete dashboard setup and
   assign project roles. The first credential management request upgrades
   the token database in place. Existing unbound rows appear as legacy tokens
   to administrators. No identity is inferred from a project or an owner label.
2. Issue one bound token per independent worker. Before upgrading, finish
   outstanding label-based claims, reset them or let their leases lapse.
   Reuse each worker's token across commands and reconnects.
3. Replace each client’s `TIDETABLE_TOKEN`, restart long-running clients and
   verify `tidetable --server https://hub.example ready myproject` against
   the intended project. Revoke retired credentials by prefix.
4. Set `TK_MULTI_USER=1` in the core environment and recreate the core
   (`docker compose up -d --force-recreate core`). Shared and unbound tokens
   now fail project requests, discovery and streams. Legacy token minting
   is refused. The separate project registration endpoint still uses the
   administrative `TK_API_TOKEN`. Keep it private.
5. If an unmigrated client must be restored, switching back to `0` and
   recreating the core reopens shared and unrevoked legacy access globally.
   Bound credentials continue to honor role limits in both modes. Avoid
   downgrading to a binary that ignores principal bindings.

## Rehearse migration and rollback

With Docker Compose, Python and dashboard dependencies installed (npm ci in
web/), run `python tests/multi_user/rehearse.py` from the repository root.
The harness creates an isolated Compose project with Authentik and PostgreSQL.
It seeds users and authorization codes inside Authentik. Discovery, PKCE
exchange, signing, dashboard verification, cookies, invitations and live
grant loss use the real provider and dashboard handler over loopback.
Check interactive login and TLS separately on the target host. The harness
removes its containers and database volume on exit. Pass the path to a
locally built Rust tidetable executable as the single argument to run the
same rehearsal against Rust. Without an argument it uses Python.

For offline parity, set TIDETABLE_PYTHON to the Python interpreter path and
run `cargo test --locked --test hub` from `crates/tidetable-core/`. This runs
the same permission fixture and recovery scenarios against the Rust server.
Run Python unittest discovery as well to exercise the Python server.

For the offline test with fixture identities, run
`python -m unittest discover -s tests -p test_rollout.py`. It drains a legacy
claim, races two workers, revokes an agent, restarts in strict mode and
restores a stopped backup in compatibility mode.

1. Pause writers, stop services and back up the registry, all referenced todos
   and adjacent event logs, access, token and session databases (including
   SQLite sidecars), dashboard-auth volume, configuration and pinned image
   versions. Protect secrets separately. Preserve absolute paths on restore.
2. After migration and revocations, take a second stopped backup. Restore
   in isolation. Compare todo and event bytes, verify admin access with
   bootstrap unset, check visible projects and confirm revoked tokens fail.
   Older snapshots can re-enable credentials. Reapply later revocations and
   reconcile newer work before reopening traffic.
3. Prefer rolling back the mode with current data and a binding-aware binary.
   Keep the hub isolated while testing legacy access. Verify an old owner
   label cannot finish a bound claim and the correct worker can resume it.
   Return to strict mode once clients have migrated.

## Testing access controls

The [permission fixture](../tests/fixtures/permissions.json) names every route by
method and template. Use it as expected results for Python and Rust tests, independent
of the implementation.

## Claims and recovery

Each bound credential selects one worker per project. The public claim
identifier contains the verified principal, project slug and credential
row ID. It contains no bearer secret. Two clients sharing a credential
are the same worker, even when their `--owner` labels or hosts differ.
Separate credentials for the same account identify different workers.

Repeat `start` to renew your own live lease. After expiry, use `start` to
acquire a fresh lease before finishing or deferring work. A heartbeat only
updates presence. It cannot set a bound worker's task or lease expiry.

To release a stranded claim, a Maintainer inspects the holder and event
base, then resets against the observed base. For example, if the base was 42,

```bash
tidetable --server https://hub.example reset demo 1.0.1 --base 42 --force --reason "Worker laptop retired"
```

Review any conflict before retrying. The reset returns the task to pending.
The new worker must claim it separately. For bound credentials, `--force`
on `start`, `done`, `reset`, `look-defer` and `status` requires a Maintainer
and a nonblank reason. Only reset can remove another worker's live claim.
Successful overrides record the actor, worker, previous holder if any,
reason and outcome in project history. Keep secrets out of the reason.

## Who is acting?

* **Person.** After Authentik login, Better Auth binds the validated OIDC
  [issuer and subject](https://openid.net/specs/openid-connect-core-1_0.html#ClaimStability)
  to an immutable hub principal ID. Check the configured issuer, audience, signature,
  lifetime and login flow before binding. Never merge by email or display name.
  The dashboard keeps its session server-side and forwards short-lived proof the
  hub verifies for its own audience. A forwarded username alone carries no authority.
* **Service agent.** Each service has its own hub-issued principal ID and explicit
  Agent memberships. A credential resolves to one principal. Rotation preserves
  that ID. An agent cannot inherit human roles or administer credentials.
* **Worker.** The hub binds a worker ID to a principal and project. Separate
  concurrent workers receive distinct credentials. A CLI can resume its default
  worker across commands by presenting the same binding. The server verifies that
  binding on every request. Host, PID, display name, owner, actor and agent_id are
  labels only. Neither a public worker ID nor a copied label proves ownership.

## Permission matrix

Admin is a global role. Project roles apply independently to each slug. An Admin
needs explicit project membership to read or change a roadmap. Record grants,
including self-grants, in the administration audit log.

| Operation | Admin alone | Maintainer | Developer | Viewer | Agent |
| --- | --- | --- | --- | --- | --- |
| Register projects, administer users, teams, memberships and global roles | Yes | — | — | — | — |
| Issue machine tokens or revoke any credential | Yes | — | — | — | — |
| Manage own personal credentials within existing grants | — | Yes | Yes | Yes | — |
| Discover authorized projects, read data, replay and follow events | — | Yes | Yes | Yes | Yes |
| Claim available work, renew own lease, report own presence | — | Yes | Yes | — | Yes |
| Complete, defer or reset own live claim | — | Yes | Yes | — | Yes |
| Clear a human review | — | Yes | Yes | — | — |
| Add phases or tasks, edit metadata, retire or reopen work | — | Yes | — | — | — |
| Recover another worker’s claim or request a supported force operation | — | Yes | — | — | — |

### How to apply the matrix

1. Authenticate first. Reject missing, invalid, expired, revoked or disabled
   identities with 401. In multi-user mode the shared legacy bearer and unbound
   machine tokens cannot act as principals. Bootstrap the first admin separately.
2. Combine current direct and team grants within the requested project. Intersect
   them with the credential’s slug list and scopes. Reads require read scope and
   project mutations require write scope. A wildcard cannot add a role. Personal
   credentials cannot confer global administration. Check the target principal’s
   grants when minting. Prevent removal of the last active admin.
3. [Deny by default](https://cheatsheetseries.owasp.org/cheatsheets/Authorization_Cheat_Sheet.html#deny-by-default).
   Reject unauthorized operations with 403 before loading project data. Filter
   discovery, stream replay and live delivery per project, including requests
   without a slug filter. Empty grants yield an empty project list and no events.
   Recheck before delivery and stop access when a grant or session expires.
4. Apply claim rules under the existing write lock. Keep prerequisite, stale-base,
   status and lease checks in the shared transition logic. Use the verified
   principal and worker pair for next, start, refresh and release. Heartbeat
   updates presence only. A sibling worker gets the same conflict as a stranger
   on a live claim (409). After expiry, acquire a fresh claim before finishing.
5. Developers and agents must hold the live claim to finish, defer or reset.
   A Maintainer may also transition unclaimed work or reopen a completed task.
   Force requires both the underlying permission and Maintainer, a supported
   verb and a recorded reason. It cannot grant access, bypass stale-base checks
   or steal a live claim through start. Recover with an explicit forced reset
   before reassignment. For overrides record the verified actor, worker, prior
   holder, reason and outcome with the transition. Never log bearer secrets.
   Leave local file workflows unchanged.

## Examples

Sam is Developer on alpha and Viewer on beta. Sam can follow both streams,
claim alpha work and read beta history. A beta write fails even with a
write-capable credential. The builder service can work only on alpha and
cannot clear human reviews. Lee has signed in without membership and sees
an empty list. Ops can register a project as Admin but needs a project grant
to see its tasks.
