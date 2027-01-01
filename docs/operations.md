# Operations

What an operator of an aicortex instance watches and does. The settings are in
[configuration.md](configuration.md).

The commands are for the compose file in `docker/`, run from the root of this
repository. In another deployment the part after the service's name is the same.
What a command prints is shown below it; `...` stands for what differs.

## First boot

1. Start the instance:

   ```sh
   docker compose -f docker/compose.yml up --build --detach
   ```

2. Read the administrator's sign-in. It is printed once, in this log:

   ```sh
   docker compose -f docker/compose.yml logs --no-log-prefix aicortex | grep -A 5 'first-boot:'
   ```

   ```text
   first-boot: keys generated
   rauthy admin:      admin@localhost
   rauthy password:   ...
   rauthy api token:  ...
   These are printed once. The password is rauthy's bootstrap password; change it at first login.
   ```

   Store all three in a password manager. Do not paste them into a chat or a
   ticket. Every instance has its own, and a password manager may offer the one
   of another instance on the same host name.

3. Check that it is ready:

   ```sh
   curl http://localhost:8460/readyz
   ```

   ```text
   {"ledger":"verified","status":"ready","store":"up"}
   ```

4. Give the administrator a passkey. The identity provider, rauthy, lets nobody
   administer it with a password alone. Sign in at
   `http://localhost:8460/auth/v1/account`, change the password, and register a
   passkey there. Sign out and in again with it, then open
   `http://localhost:8460/auth/v1/admin`. Without the passkey the administration
   answers:

   ```text
   "error":"MfaRequired","message":"Rauthy admin access only allowed with MFA active"
   ```

   Register a second passkey and keep it elsewhere: it is the way back in when
   the first is lost.

5. Make an operator. In the administration, create the role `aicortex_operator`
   and give it to the person who operates the instance. The role is read at
   sign-in, so that person signs in again.

## Who may register a client

`RAHI_IDP_REGISTRATION` decides it, and each deployment states its value.

- `open`, which the compose file sets, lets anyone who can reach the instance
  register a client. It lets nobody sign in as a person. Connecting a client is
  then a URL and a sign-in. An address may register one client an hour; the next
  is refused with status 429 until the hour is over.
- `token`, the default of the image, refuses a client that does not bring the
  instance's registration token. A URL alone then connects nothing.

The compose file publishes its port on this machine only. Before you publish it
further, choose again: with `open`, everyone who reaches the port may register a
client. To print the token that `token` asks for, which is a secret:

```sh
docker compose -f docker/compose.yml exec aicortex aicortex idp registration-token
```

## Adding a user

An administrator adds a person in the administration of step 4 above, under the
users. The person then opens `http://localhost:8460/auth/v1/account` and signs in.

Nothing is set up in aicortex: a person's memories belong to their account from
the first one on, and no other account reads them.

To remove a person, first let them delete their memories with a client, one by
one: no command erases a whole scope yet, and deleting the account leaves the
memories in the store. Then show the account, and delete it with `--yes`:

```sh
docker compose -f docker/compose.yml exec aicortex aicortex idp delete-user <id>
```

```text
user <id> person@example.com
error: validation: <id> is not deleted: pass --yes to delete it
```

## Connecting a client

A client needs the address `http://localhost:8460/mcp` and a sign-in. For Codex,
add this to `~/.codex/config.toml`:

```toml
[mcp_servers.aicortex]
url = "http://localhost:8460/mcp"
```

```sh
codex mcp login aicortex
```

The browser opens for the sign-in. After it, Codex lists seven tools of
`aicortex`. The guides for the other clients are in `clients/`, and
`clients/matrix.toml` says which client was verified, at which version.

## Starting with an embedding model

Without an active embedding model an instance keeps what you capture, but recall
does not search by the words of a question: it returns recent memories and those
linked to an entity the question names. `docker/compose.model.yml` builds the
image with the model that recall is measured with (spec 040).

1. Fetch the model, once. This checks each file against its pinned SHA-256 and
   refuses any other:

   ```sh
   make eval-model
   ```

   It ends with `eval: fetched the model into` and the directory. To use files
   you already have, name their directory in `AICORTEX_MODEL_DIR` and check them
   there yourself before the build:

   ```sh
   cd "$AICORTEX_MODEL_DIR" && shasum -a 256 model.safetensors tokenizer.json
   ```

   ```text
   f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2  model.safetensors
   e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50  tokenizer.json
   ```

2. Build and start. The build checks the files again and stops at a wrong one:

   ```sh
   docker compose -f docker/compose.yml -f docker/compose.model.yml up --build
   ```

   `curl http://localhost:8460/readyz` answers with `"status":"ready"`.

3. The instance activates the model itself, because it is the first one of this
   store. The log says so, and how many memories were stored before it:

   ```sh
   docker compose -f docker/compose.yml logs aicortex | grep 'first embedding model'
   ```

   Memories stored before have no vectors yet. An operator starts the pass that
   makes them: see "Changing the embedding model", from step 3.

## Calling an operator route

The routes under `/operator` need a browser session of a person with the role
`aicortex_operator`. A client's token carries no role, so no client can call them.

1. Sign in at `http://localhost:8460/session/login`.
2. The page that follows is empty or says 404: the instance has no pages of its
   own. Open the browser's console there and paste this:

   ```js
   const operator = async (method, path, body) => {
     const token = document.cookie.match(/(?:^|; )(?:__Host-)?csrf=([^;]+)/)[1];
     const headers = { "x-csrf-token": token };
     if (body) headers["content-type"] = "application/json";
     const answer = await fetch("/operator" + path, { method, headers, body: body && JSON.stringify(body) });
     return [answer.status, await answer.json()];
   };
   ```

3. Call a route with it. `<scope id>` is the `scope_id` of a scope, from
   [the list of scopes](#seeing-the-scopes):

   ```js
   await operator("GET", "/embedding/status?scope_id=<scope id>")
   ```

   Status 401 means that nobody is signed in. Status 403 with `"error":"denied"`
   means that the role is missing, or was given after the sign-in.

## Seeing the scopes

```js
await operator("GET", "/scopes")
```

```text
[200, {"next": null, "scopes": [{"scope_id": "...", "owner": "...", "kind": "personal", "created": 1798000000,
  "memories": {"active": 12}, "reviews": {"quarantine": 1}, "runs": {},
  "dead_letters": {"embedding": 0, "extraction": 0}, "dead_deliveries": 0, "reports": 0,
  "report_lines": 0}]}]
```

`owner` is the id of the person at `/auth/v1/admin`; an erased scope shows none.
The name of a project or a share is not shown. An answer has 50 scopes, or as many
as `?limit=` says, up to 200. If `next` is not null, ask again with
`?after=<next>`.

## Draining dead letters

A dead letter is embedding or extraction work that used up its attempts. The
memory is kept, but the vector search or the graph does not find it.

1. Find the scopes that have some: `dead_letters` in
   [the list of scopes](#seeing-the-scopes).
2. See why the work failed:

   ```js
   await operator("GET", "/dead-letters?scope_id=<scope id>")
   ```

   ```text
   [200, {"dead_letters": [{"id": "...", "processor": "embed.r1", "processor_revision": "...",
     "attempts": 5, "error_class": "provider_error", "created": 1798000000, "can_requeue": true}],
     "next": null, "scope_id": "..."}]
   ```

3. Remove the cause first, for instance a provider that does not answer. Work
   that was put back has all its attempts again; `attempts` goes on counting.
4. Put the work back in its queue. One call takes up to 200 pieces; with an `id`
   from the list it takes that one:

   ```js
   await operator("POST", "/dead-letters/requeue", { scope_id: "<scope id>" })
   ```

   ```text
   [200, {"dead_letters": {"embedding": 0, "extraction": 0}, "limit": 200, "requeued": 1, "scope_id": "..."}]
   ```

5. Look again later. Work that used up its new attempts is back in the list.

Work with `"can_requeue": false` belongs to a model or an extractor that is no
longer in use, and stays. For a model, start a pass with the active one
([step 5](#changing-the-embedding-model)); the work leaves the list when its
memory has a vector of that model.

## Waking the recipients of a coordination request again

When nobody fetches a coordination request, its recipients are woken again, later
each time. After twelve times, over three to five days, that ends. The request stays
open and can still be fetched.

1. Find the scopes that have some: `dead_deliveries` in
   [the list of scopes](#seeing-the-scopes). The owner of the scope sees which
   requests they are, in their outbox.
2. Start over with them. One call takes up to 200. With
   `request: { id: "<request id>", revision: 1 }` beside the scope it takes those of
   that revision:

   ```js
   await operator("POST", "/coordination/requeue", { scope_id: "<scope id>" })
   ```

   ```text
   [200, {"dead_deliveries": 0, "limit": 200, "requeued": 1, "scope_id": "..."}]
   ```

The recipients are woken within a minute. A recipient that does not read its inbox
does not notice that either: ask whoever runs it.

## When a coordination scope takes no more reports

A scope keeps 10,000 reports with the bytes they came in. After that each new one is
refused with the code `limit_reached`, and `aicortex_coordination_reports_refused_total`
rises. Requests and their steps go on. `reports` in
[the list of scopes](#seeing-the-scopes) shows which scope it is.

`reports` has changed its meaning: it counts the reports that still have their bytes, and
it used to count all of them. Compare an older number with `report_lines`.

Reports are not removed by themselves. The owner of the scope makes room, signed in as
themselves with `coordination.admin`; an operator cannot do it for them:

```text
POST /api/v1/coordination/reports/remove
{"scope": {"kind": "project", "project": "...", "owner": "..."}, "before": 1790000000}
```

```text
{"removed": 1000, "more": true, "copies_remain": ["exported archives", "backups"]}
```

This removes the bytes of the oldest reports that were recorded before that time, 1,000 in
a call. Repeat it while `more` is true. It cannot be undone. What a report found stays, but
what its evidence pointed to is gone (`report_removed`). These keep their bytes: a report
about a request that is not closed, one under a conflict that is open, and a settlement.
So when it answers `"removed": 0` and the scope is still full, close requests or settle
conflicts first.

When the owner erases a request, the reports about it lose their bytes too and take no
room any more.

The line of a report stays when its bytes are gone, and a scope has at most 100,000 of
them (`report_lines`). The refusal then names the limit `lines of reports`, and only
erasing the scope makes room.

## Undoing a curation run

An operator starts and undoes runs only in scopes they own. In any other scope the
owner does it; the operator can tell them the id of the run.

1. Find the run. For a scope of your own:

   ```js
   await operator("GET", "/curation")
   ```

   ```text
   [200, {"runs": [{"id": "...", "worker": "expire", "state": "completed", "retired": 2, ...}], "workers": {...}}]
   ```

   For any scope, by its id:

   ```js
   await operator("GET", "/runs?scope_id=<scope id>")
   ```

   ```text
   [200, {"curation": [{"run_id": "...", "worker": "expire", "state": "completed", "retired": 2, ...}], "sources": [], "scope_id": "..."}]
   ```

2. Undo it, within 30 days of its start:

   ```js
   await operator("POST", "/curation/<run id>/undo")
   ```

   ```text
   [200, {"run": "...", "decision_id": "...", "restored": 2, "withdrawn": 0, "left": []}]
   ```

   `left` names what changed after the run and stays as it is.

Without more, these are the runs of your personal scope. For a project, add
`?scope=project&project=<name>` to the path. `POST /curation/run` gives each worker
that the scope enabled one pass now.

## Exporting a scope

An operator exports only scopes they own. These routes answer with a file, so they
need a helper of their own, beside `operator`
([Calling an operator route](#calling-an-operator-route)):

```js
const save = async (path, name) => {
  const token = document.cookie.match(/(?:^|; )(?:__Host-)?csrf=([^;]+)/)[1];
  const answer = await fetch("/operator" + path, { method: "POST", headers: { "x-csrf-token": token } });
  if (!answer.ok) return [answer.status, await answer.text()];
  const link = document.createElement("a");
  link.href = URL.createObjectURL(await answer.blob());
  link.download = name;
  link.click();
  return answer.status;
};
```

The memories, as an archive that another instance imports. For a project, write
`project:<name>` instead of `personal`:

```js
await save("/scopes/personal/export", "aicortex-export.tar")
```

The captured queries of a scope whose owner turned capture on, one JSON object to a
line. The ledger records who exported them and how many there were:

```js
await save("/query-capture/export", "aicortex-queries.ndjson")
```

Both print `200`, and the browser saves the file. It is not encrypted.

The coordination of a project is not in that archive. It is in one that a client gets
from `POST /api/v1/scopes/project:<name>/export` with a token of the project's owner
for `memory.read`, `coordination.read` and `coordination.admin`.

An import into a project takes the coordination of an archive when its client's token
holds `coordination.write`, and leaves it out otherwise. It becomes history: it opens no
request and lets nobody in. A scope that was erased cannot recognise what it had, so there
the import leaves the coordination out and answers `"coordination": "scope_erased"`. A
person with `coordination.admin` brings it in by `"coordination": "again"` in the request.
The answer is then `imported_again`, and the ledger records it. Where nothing was erased
the answer is `imported`, with that word or without it.

An archive is a copy. What is erased here afterwards, a memory or the texts of a
coordination request, stays in the archives that were made before. Delete those too.

## Changing the embedding model

Vectors of two models are never compared, so a new model needs a pass over what
is stored. Until the pass has covered a scope, recall there finds less.

1. Take a backup.
2. Set the new model's `AICORTEX_EMBED_` settings
   ([configuration.md](configuration.md)), or build the image with it, and start
   the instance again. The old model stays active.
3. Make the configured model the active one. This also answers for a model that
   is active already, with `"changed": false`:

   ```js
   await operator("POST", "/embedding/activate")
   ```

   ```text
   [200, {"changed": true, "model_id": "...", "revision": 2}]
   ```

4. See what the pass will do in a scope, and what it costs. A local model costs
   nothing:

   ```js
   await operator("POST", "/embedding/reembed", { scope_id: "<scope id>", dry_run: true })
   ```

   ```text
   [200, {"dry_run": true, "memories": ..., "chunks_to_embed": ..., "pricing": "local", ...}]
   ```

5. Start it, scope by scope. One call takes 100 memories. While the answer says
   `"more": true`, call again with its `cursor`:

   ```js
   await operator("POST", "/embedding/reembed", { scope_id: "<scope id>" })
   ```

   ```text
   [200, {"cursor": "...", "more": true, "staged": 100}]
   ```

6. Wait until `embedded` is `total` for the new revision:

   ```js
   await operator("GET", "/embedding/status?scope_id=<scope id>")
   ```

   ```text
   [200, {"coverage": [{"embedded": ..., "revision": 2, "total": ...}], ...}]
   ```

7. Remove the vectors of the old one. This is refused while the coverage is not
   full:

   ```js
   await operator("POST", "/embedding/drop", { scope_id: "<scope id>", revision: 1 })
   ```

   ```text
   [200, {"dropped": 1}]
   ```

## Backup

One archive holds the memories, the accounts and the keys. It is encrypted.

1. Take it, while the instance runs. It may wait a minute or two when another
   backup was just taken:

   ```sh
   docker compose -f docker/compose.yml exec aicortex aicortex backup
   ```

   ```text
   backup: rahi-backup-<time>.tar.age (... bytes, ... parts) at /data/backups/rahi-backup-<time>.tar.age
   ```

2. Copy it off the volume, because a lost volume takes its backups with it:

   ```sh
   docker compose -f docker/compose.yml cp aicortex:/data/backups/rahi-backup-<time>.tar.age .
   ```

3. Once per instance, and again after `aicortex backup rekey`, copy the key that
   opens its archives. **Without this file no archive can be opened.** Keep it
   apart from the archives, as you would keep a password:

   ```sh
   docker compose -f docker/compose.yml cp aicortex:/data/keys/backup.key .
   ```

To send the archive to object storage, let the manifest reach it and set the
settings, both under "Backup to object storage" in [configuration.md](configuration.md).
Then name the bucket:

```sh
docker compose -f docker/compose.yml exec aicortex aicortex backup --to s3://bucket/aicortex
```

Judge a scheduled backup by a recent archive in the bucket, not by the status of
the job that takes it. List the bucket and read the time in the newest name. Try
a restore from time to time.

## Restore

A restore goes onto a new, empty volume. The old one stays as it is until you
remove it.

1. Put the archive and `backup.key` into a directory `restore` here. On Linux the
   container's user, 10001, must be able to read both.
2. Stop the instance. This keeps its volume:

   ```sh
   docker compose -f docker/compose.yml down
   ```

3. Get the version of this repository that wrote the archive, and build it. The
   next step uses the image that was built last, whatever version is checked out:

   ```sh
   docker compose -f docker/compose.yml build
   ```

4. Restore under another project name, which gives it a volume of its own:

   ```sh
   docker compose -p aicortex-restored -f docker/compose.yml run --rm \
     --volume "$PWD/restore:/restore:ro" --entrypoint aicortex aicortex \
     restore /restore/rahi-backup-<time>.tar.age --key /restore/backup.key
   ```

   ```text
   restore: applied rahi-backup-<time>.tar.age (... parts); rauthy's snapshot is at ...; marker written to ...
   restore: schema compatibility was established from ...
   ```

5. Start it, with the same `RAHI_PUBLIC_URL` as before:

   ```sh
   docker compose -p aicortex-restored -f docker/compose.yml up --detach
   ```

   `curl http://localhost:8460/readyz` answers with `"status":"ready"`. People
   sign in with the accounts they had. A client may have to sign in again.

6. Delete the copy of `backup.key` in `restore`.

What was erased after the backup was taken is back after the restore. Erase it
again.

## Upgrade

1. Take a backup and copy it off the volume. **There is no way back to the
   version before except that backup.**

   With more than one node: **stop every node before you start a version that
   brings a migration that is not additive.** If you do not know whether it does,
   stop every node. A node left running answers 503 from such a migration until
   it is replaced, so choose a quiet hour.

   If the instance has a key of the old kind, read
   [The backup key of an older instance](#the-backup-key-of-an-older-instance)
   first.
2. Get the new version of this repository, and start it. The start applies the
   migrations:

   ```sh
   docker compose -f docker/compose.yml up --build --detach
   docker compose -f docker/compose.yml logs --no-log-prefix aicortex | grep '^migrate:'
   ```

   ```text
   migrate: sets now at app ..., rahi.coordination ..., rahi.receipts ...; applied: ...
   ```

   The last line is that of this start. `applied: none` means that the version
   brought no migration.
3. `curl http://localhost:8460/readyz` answers with `"status":"ready"`.

### The backup key of an older instance

An instance that was first started on a version with rahi 0.13.0 or earlier has a
backup key of an old kind. On a version with rahi 0.14.0 or later it serves, but
**every backup is refused until you replace that key.** The refusal names a
`deploy/README.md`, which is not in this repository: follow the steps here.

This prints `1` for an old key and `0` for a new one, and never the key:

```sh
docker compose -f docker/compose.yml exec aicortex grep -c '^AGE-SECRET-KEY-1' /data/keys/backup.key
```

1. **Before the upgrade**, take a backup, and copy the archive and `backup.key` off
   the volume, as under [Backup](#backup). Name the copy of the key so that you
   know it as the old one. **Archives taken so far open only with that key, on the
   version that wrote them.** Keep the key for as long as you keep them.

   If you send backups to a bucket, let the manifest of the new version reach it:
   "Backup to object storage" in [configuration.md](configuration.md).
2. Upgrade, as above.
3. **Right after it**, while the instance runs, replace the key. This also takes a
   backup and opens it with the new key:

   ```sh
   docker compose -f docker/compose.yml exec aicortex aicortex backup rekey
   ```

   ```text
   backup rekey: done; the archive above was opened with the new key
   ```

   If it was interrupted or reports a failure, run it again, even if a plain
   `backup` works in between: only this command proves the new key. Rauthy must be
   running; without it a backup is refused for that reason. Read the message, not
   only the exit code.
4. Copy the new `/data/keys/backup.key` off the volume, as under
   [Backup](#backup). Do not overwrite the copy of the old one.
5. When you have a copy of the old key, remove it from the volume:

   ```sh
   docker compose -f docker/compose.yml exec aicortex rm /data/keys/backup.key.classic-pre-056
   ```

6. If you send backups to a bucket, send one now, and look for it there. Until
   then the bucket holds nothing that the new key opens. It waits a minute or two,
   because step 3 has just taken a backup.

To go back, restore the archive of step 1 with the old key, on the version that
wrote it ([Restore](#restore)). An archive taken after the upgrade opens only with
the new key, on a version with rahi 0.14.0 or later.

## Reading the privacy state

What the instance may reach is built into it. Any person sees it, with the calls
made since the start and whether their own queries are kept, in
`GET /api/v1/status`, with a client's token. A signed-in operator sees the same
in the browser ([Calling an operator route](#calling-an-operator-route)):

```js
await operator("GET", "/status")
```

On an instance that reaches nothing and has kept no query:

```text
[200, {egress: [], features: [], outbound_calls: {}, query_capture: [...], query_capture_complete: true}]
```

An operator reads it for all scopes with the instance stopped:

```sh
docker compose -f docker/compose.yml stop
docker compose -f docker/compose.yml run --rm --entrypoint aicortex aicortex preflight
docker compose -f docker/compose.yml start
```

```text
FAIL rauthy: upstream: rauthy does not answer at ...
...
PASS app.egress: 0 egress host(s), 0 feature(s) that need one, query capture on in 0 scope(s), 0 held
  | ceiling: no egress host; every outbound call is denied
  | feature: none that needs a host
  | outbound calls: the running instance counts them (GET /api/v1/status)
  | query capture is off in every other scope
preflight: failed
error: validation: preflight failed
```

The line about rauthy, and the last two, are expected here: rauthy is stopped
too. Every other line should say `PASS`; a `WARN` says what to look at.

`app.egress` says `FAIL` when a setting names a host that the instance may not
reach.

## When the instance says it is degraded

`GET /readyz` answers 200 with `"status": "ready"` while the instance serves. When
something of the product needs you, the answer also names it:

```text
{"degraded":["dead_letters"],"ledger":"verified","status":"ready","store":"up"}
```

The status code stays 200, so an orchestrator does not take the instance out of
service. The log says why, once when it starts and once when it ends, and
`rahi_cell_readiness{check="..."}` is 0 meanwhile.

- **`embedding_model`**: an embedding model is active, and this process cannot use
  it: `AICORTEX_EMBED_*` names no model or another one, or a file of the model is
  absent. Captures are kept, but get no vectors. Correct the settings or supply the
  file ([Starting with an embedding model](#starting-with-an-embedding-model)), or
  [change the model](#changing-the-embedding-model). An instance with no active
  model is not degraded.
- **`dead_letters`**: at least one piece of embedding or extraction work used up
  its attempts. [Drain them](#draining-dead-letters); the name goes at the next
  count, within a minute on most instances. Work with `"can_requeue": false` does
  not count here, but `aicortex_embedding_dead_letters` includes that of a replaced
  model. The name also appears when no count has reached every scope for five
  minutes, which the log then says: see `aicortex_extraction_partial`.

`"status": "schema_ahead"` with a 503 is the chassis's own: the store was migrated
by a newer version, and this process no longer serves it.

## Metrics

`GET /metrics` answers in the Prometheus text format. It asks for no sign-in, so
keep it off the public address. No label names a person, a scope or a memory.

The product's own metrics are below; the chassis adds its own, for requests, the
store and the kernel's decisions. A counter starts at 0 when the instance
starts. The gauges marked "every 30 seconds" are read from the store on that
beat, so a change shows a little later.

The capture rate is the rate of `aicortex_gate_verdicts_total` with the verdict
`admit` or `quarantine`: text that is stored already counts too. It covers
captures, corrections, notes, ingest runs, imports, webhooks and the decision
feed. It leaves out dry runs, what a curator derives, and a release from
quarantine.

| Metric | Type | Labels | What it says |
|---|---|---|---|
| `aicortex_memories` | gauge | `status` | memories by status, every 30 seconds |
| `aicortex_review_items_open` | gauge | `kind` | review items that wait for a person, every 30 seconds |
| `aicortex_curation_runs_recorded` | gauge | `state` | curation runs on record by state, every 30 seconds |
| `aicortex_counts_partial` | gauge | none | 1 when the last read of the three above ran out of time, so they are a lower bound |
| `aicortex_outbound_calls_total` | counter | `host` | calls made to each outside host; absent until the first one |
| `aicortex_embedding_pending` | gauge | none | embedding work that waits, runs or is retried, every 30 seconds |
| `aicortex_embedding_oldest_pending_age_seconds` | gauge | none | the age of the oldest of it |
| `aicortex_embedding_held` | gauge | none | work of a re-embedding pass that waits at its cost cap |
| `aicortex_embedding_dead_letters` | gauge | none | embedding work that used up its attempts |
| `aicortex_embedding_partial` | gauge | none | 1 when the last read of the four above ran out of time, so they are a lower bound |
| `aicortex_extraction_dead_letters` | gauge | none | extraction work of the running extractor that used up its attempts, every 30 seconds |
| `aicortex_extraction_partial` | gauge | none | 1 when the last count of it ran out of time, so it is a lower bound |
| `aicortex_gate_verdicts_total` | counter | `verdict`, `reason` | what the write gate decided about offered memories; an admitted one has the reason `none`, and any other pair is absent until the first one |
| `aicortex_recall_channel_seconds` | histogram | `channel` | how long each channel of a recall took; a channel that was skipped is not counted |
| `aicortex_recall_truncated_total` | counter | none | recalls that a channel's time budget cut short |
| `aicortex_recall_trace_cleared_total` | counter | none | stored recall traces that the pass took an erased memory out of, or removed |
| `aicortex_query_capture_total` | counter | `outcome` | queries offered by scopes that keep them; absent until the first one |
| `aicortex_query_capture_expired_total` | counter | none | kept queries removed at the end of their time |
| `aicortex_query_capture_errors_total` | counter | none | failed removals |
| `aicortex_curation_runs_total` | counter | none | curation runs that ended |
| `aicortex_curation_errors_total` | counter | none | failed curation passes, scopes or rounds |
| `aicortex_promotion_expired_total` | counter | none | promotions that ended at their review date |
| `aicortex_promotion_expiry_errors_total` | counter | none | failed passes of that |
| `aicortex_working_notes_expired_total` | counter | none | working notes removed at the end of their time |
| `aicortex_working_notes_errors_total` | counter | none | failed removals |
| `aicortex_decision_outbox_pending` | gauge | none | Decisions that wait to be written to the ledger |
| `aicortex_decision_append_failures_total` | counter | none | failed attempts to write one |
| `aicortex_decision_outbox_errors_total` | counter | none | passes over them that failed on the store |
| `aicortex_notifications_waiting` | gauge | none | notices of writes that were left unpublished at the last count, one each minute |
| `aicortex_notifications_stuck` | gauge | none | 1 when two counts in a row, a minute apart, found the same notice first: something keeps them from being removed |
| `aicortex_notifications_errors_total` | counter | none | passes over them that failed |
| `aicortex_coordination_dead_total` | counter | none | coordination requests, by delivery, whose recipients are not woken any more because nobody fetched them |
| `aicortex_coordination_wakeup_errors_total` | counter | none | passes over them that failed |
| `aicortex_coordination_reports_refused_total` | counter | none | reports that were not kept because their scope has 10,000 with their bytes or 100,000 lines, brought up to date each minute |
| `aicortex_credentials_resealed_total` | counter | none | source credentials sealed again under a new key |
| `aicortex_credentials_unopened` | gauge | none | source credentials the previous key could not open in the last pass |
| `aicortex_credential_reseal_errors_total` | counter | none | failed passes of that |
