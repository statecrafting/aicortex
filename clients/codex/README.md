# Codex

Everything here is generated from `clients/matrix.toml` and the deployment's
public URL: `GET /api/v1/clients/codex` returns the snippet with your URL
filled in, so copy that rather than editing a placeholder. The matrix row
for this client says whether it is verified; read it before relying on it.

## Connect (one URL)

Add the `[mcp_servers.aicortex]` table from the served snippet to `~/.codex/config.toml` and run `codex mcp login aicortex` to complete the browser sign-in.

No key is pasted anywhere, because none exists.

## Install the capture hook

1. Copy this repository's `clients/` directory to `~/.aicortex/clients/`
   (the hook imports `../capture-core.mjs`). Node 20 or newer is required.
2. Add the `notify` line from the served snippet. Codex passes one JSON argument per completed turn holding the user's messages and the assistant's last message; any other notification type sends nothing.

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

    node ~/.aicortex/clients/sign-in.mjs codex <your URL>

The command shows an address and a code. Approve the code in the browser. No key
is pasted and no token is printed. The tokens are kept in
`~/.aicortex/codex.token`, readable by you alone, and sent only to that URL. They
carry `memory.read` and `memory.write`; `memory.promote` is never requested
(B-6). The hook renews them itself. After 24 hours without use, sign in again;
`~/.aicortex/hook.log` says when that is needed.

To sign out this hook and no other:

    node ~/.aicortex/clients/sign-in.mjs --out codex

You can also remove the hook's device on your account page. An access token it
already has then stays valid until it expires, ten minutes at most by default.

A token from elsewhere still works: the hook sends `AICORTEX_ACCESS_TOKEN`, or a
bare token in that file, as it is and does not renew it.

Fixtures for this client are in `fixtures/`; the test
`cargo test -p aicortex-api --locked --test clients` drives them.
