# Claude Code

Everything here is generated from `clients/matrix.toml` and the deployment's
public URL: `GET /api/v1/clients/claude-code` returns the snippet with your URL
filled in, so copy that rather than editing a placeholder. The matrix row
for this client says whether it is verified; read it before relying on it.

## Connect (one URL)

Run `claude mcp add --transport http aicortex <your URL>/mcp`, then `/mcp` inside Claude Code, choose `aicortex`, and complete the browser sign-in.

No key is pasted anywhere, because none exists.

## Install the capture hook

1. Copy this repository's `clients/` directory to `~/.aicortex/clients/`
   (the hook imports `../capture-core.mjs`). Node 20 or newer is required.
2. Add the `SessionEnd` entry from the served snippet to `~/.claude/settings.json`. The hook reads the session transcript: only `text` blocks of user and assistant messages count; `tool_use` and `tool_result` blocks and meta entries are skipped. It reads a transcript only as a `.jsonl` file under Claude Code's projects directory (`~/.claude/projects`, or `$CLAUDE_CONFIG_DIR/projects`); any other path is not read.

## What automatic capture sends

Only durable items, never runtime state (spec 022 B-8). The hook sends a
line that a user or assistant message writes under one of five labels, and
each label names one memory kind:

| Label | Kind |
|---|---|
| `Preference:` | `Preference` |
| `Correction:` | `Correction` |
| `Decision:` | `Decision` |
| `Commitment:` | `Task` (a commitment that outlives the session, never progress) |
| `Remember:` | `Fact` (something you asked to keep) |

It never sends runtime state: work in progress, tool output, local file
system paths, connection or server settings, credentials, or which plugins,
servers, hooks, or skills are active. The hook decides by the structure the
client exposes (event type, tool name, message role) and never asks a model;
the write gate stays the backstop for credentials. A line without a
label at its start is never sent.

The hook never disturbs the client, so it shows you nothing. Each run adds one
line to `~/.aicortex/hook.log`: how many items were sent and what became of them,
that there was nothing to send, or what failed. The text of a memory is not in
it. No new line means the hook did not run.

## Turn automatic capture off

Set `AICORTEX_CAPTURE=off` in the environment the client runs in, or remove
the hook entry below. Connecting the server does not depend on either.

## Credentials for the hook

The hook is a separate process from the client, so it cannot borrow the
client's session. Sign it in once:

    node ~/.aicortex/clients/sign-in.mjs claude-code <your URL>

The command shows an address and a code. Approve the code in the browser. No key
is pasted and no token is printed. The tokens are kept in
`~/.aicortex/claude-code.token`, readable by you alone, and sent only to that URL. They
carry `memory.read` and `memory.write`; `memory.promote` is never requested
(B-6). The hook renews them itself. After 24 hours without use, sign in again;
`~/.aicortex/hook.log` says when that is needed.

To sign out this hook and no other:

    node ~/.aicortex/clients/sign-in.mjs --out claude-code

You can also remove the hook's device on your account page. An access token it
already has then stays valid until it expires, ten minutes at most by default.

A token from elsewhere still works: the hook sends `AICORTEX_ACCESS_TOKEN`, or a
bare token in that file, as it is and does not renew it.

Fixtures for this client are in `fixtures/`; the test
`cargo test -p aicortex-api --locked --test clients` drives them.
