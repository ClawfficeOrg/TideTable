# TideTable in the Codex right sidebar

In this checkout, select **TideTable** in the Codex top bar's project actions.
Open the printed local link in the right sidebar browser and leave the terminal
running. The action serves `docs/todo.json` with editing enabled. It works
independently of the plugin. If the action is missing, select the TideTable
local environment in Codex.

From a TideTable checkout, use a Python 3.10+ environment with TideTable installed
(`python -m pip install .`). Register the local marketplace and install the plugin
with the Codex CLI:

```sh
codex plugin marketplace add ./integrations/codex
codex plugin add tidetable@tidetable-local
```

Open a project in Codex desktop and ask **Open the TideTable panel in the right
sidebar**. You can specify a file or ask for a read-only panel. The plugin opens
a browser tab alongside the chat. It does not add a permanent toolbar button.

- **Now** shows active work, tasks ready to run together, shared paths and blockers.
- **Phases** lists the whole roadmap. Expand a task for its goal, criteria, files
  and claim. Start work, mark it done or defer it for review.
- **Review** shows deferred tasks. Approve them or return them to pending.

The panel refreshes every five seconds. Changes require confirmation and go through
`python -m tidetable --local`. The default claim owner is `TIDETABLE_OWNER` or
`codex@<hostname>`. Hub projects are unsupported. Use the TUI for hub mode.

For a manual launch from the checkout:

```sh
python integrations/codex/tidetable/skills/tidetable-panel/panel.py docs/todo.json --read-only
```

Open the printed URL in the right sidebar browser. Keep the full URL private.
Its fragment grants access to that session. Close the tab to let the loopback
server exit after ten idle minutes, or stop the process with Ctrl+C.

To uninstall, run `codex plugin remove tidetable@tidetable-local` followed by
`codex plugin marketplace remove tidetable-local`.
