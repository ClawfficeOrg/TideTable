# Local CLI parity

From the repository root, install the Python package and run the executable
test with the same interpreter. In PowerShell:

```powershell
python -m pip install .
$env:TIDETABLE_PYTHON = "python"
cargo test --locked --manifest-path crates/tidetable-core/Cargo.toml --test golden -- --nocapture
```

The core CI job sets this variable on Windows and Linux. Cargo supplies its
own `tidetable` executable to `run.py`. The script checks the Rust version
marker before running cases. Local parity cases use `--local`,
an explicit todo path for roadmap commands and `--json` for machine-only
reads. For example, `cargo run --locked --manifest-path crates/tidetable-core/Cargo.toml --bin tidetable -- --local ready examples/simple-project.json --json`.
The release report only prints the proposed tag command.

## What a fixture records

Each file under `fixtures/` contains one starting roadmap, environment
overrides, optional event history, and cases with the exact argument list,
exit code and UTF-8 stdout. Every case gets fresh copies for Python and
Rust. Changes from a previous case cannot prime the next case. User and
repository agent configuration are isolated.

- Compare JSON after canonicalizing object order and whitespace. Duplicate
  keys fail. Types, array order and nesting must match.
- Compare exit codes and ordinary text exactly. Windows output must use
  CRLF, stored as LF in the fixtures. Before replacing dynamic values, check
  that a new lease starts during the command and lasts the requested number
  of minutes. The release command's temporary directory becomes `<root>`.
- Compare sidebar sections and line widths, and Markdown heading, checkbox,
  task ID and detail structure. Wording can change.
- The `race` entry runs Python against Python, Rust against Rust and Python
  against Rust. Each pair shares a fresh file. One process must win, the
  other must report the live claim, and the saved owner and sole start
  event must agree.

## Updating a contract

Edit the fixture input and argv, then run `python tests/parity/run.py --record`
from the repository root to capture Python output. Review the fixture diff
before accepting it. Normal tests never rewrite the goldens. Run the Cargo
test above to check both implementations against the reviewed results.

## Hub parity

With `TIDETABLE_PYTHON` set, `cargo test --locked --test hub` in
`crates/tidetable-core` runs `hub.py` on ephemeral loopback ports. It
compares status codes, JSON, saved files, SSE replay and scoped refusals.
The harness also runs the existing remote client tests with both clients
against the Rust server. It uses test-only databases and credentials.

Set `TIDETABLE_TEST_HUB_BIN` to the absolute path of the built Rust binary
and run `cargo test --locked --test hub` in `tui` to exercise the real TUI
HTTP adapter. The core projection test uses in-memory SQLite by default.
For a disposable local PostgreSQL instance, set `TT_TEST_POSTGRES_PORT`
and `TT_TEST_POSTGRES_PASSWORD` for its postgres user. The test creates
a schema in a transaction and rolls it back.
