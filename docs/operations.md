# Operations

What an operator of an aicortex instance watches and does. The settings are in
[configuration.md](configuration.md).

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
   makes them: `POST /operator/embedding/reembed`, from a signed-in browser
   session that has the role `aicortex_operator`. A client's token carries no
   role, so no client can do it. **That path is untested end to end.** A later
   change of model is an operator's act too, `POST /operator/embedding/activate`.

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
| `aicortex_credentials_resealed_total` | counter | none | source credentials sealed again under a new key |
| `aicortex_credentials_unopened` | gauge | none | source credentials the previous key could not open in the last pass |
| `aicortex_credential_reseal_errors_total` | counter | none | failed passes of that |
