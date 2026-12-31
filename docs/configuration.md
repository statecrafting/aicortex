# Configuration

An instance is configured by its environment. This document names every setting
that aicortex reads and every one that its chassis, rahi, reads for it (spec 043
B-4). `apps/aicortex/tests/configuration.rs` fails when one is missing here.

How to read the tables:

- **Default** is what an unset variable means. "None" says that the feature it
  serves is then off, or that the setting has no effect.
- **While running** says when a change takes effect. `serve` reads its
  environment once, so for most settings that is a restart. Settings that a
  command reads apply to the next run of that command.
- **Owner** is the spec that defines the setting. `rahi://031` is spec 031 of
  the chassis.

A value that cannot be read is an error that names the setting, either from
`aicortex preflight`, which checks without serving, or when `serve` starts. For
the two settings that accept `true` or
`1`, anything else means `false`.

Four settings are secrets, and so are the two backup keys: they are marked
**secret** below. Set them from the deployment's secret store, not in a file
that is committed.

## What a first instance needs

`RAHI_PUBLIC_URL` is the only required setting. State `RAHI_IDP_REGISTRATION`
too, because it decides who may register a client (see below). Without an
embedding model the instance captures and recalls by text alone; the settings
under "Embedding" name one.

## Embedding

The local provider runs in the process and sends nothing out. Its two files are
pinned by digest. When one is absent, `serve` fetches it once from its URL, and
only if the manifest allows that host.

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `AICORTEX_EMBED_PROVIDER` | `local` | `local`, `remote` or `off`. This build links no remote client, so `remote` is checked and its calls then fail | restart | 015 |
| `AICORTEX_EMBED_MODEL` | none: no provider, and no vectors | the model's name; required when a provider is set | restart | 015 |
| `AICORTEX_EMBED_DIMS` | none; required with a model | the vector width, 1 to 65535 | restart | 015 |
| `AICORTEX_EMBED_NORMALIZED` | `true` | `true` or `false`: whether the vectors have length one | restart | 015 |
| `AICORTEX_EMBED_MAX_TOKENS` | `512` | a whole number: the tokens read of each text | restart | 015 |
| `AICORTEX_EMBED_MODELS_DIR` | `models` in the working directory | the directory that holds the model's files | restart | 015 |
| `AICORTEX_EMBED_WEIGHTS_FILE` | none; required with a local model | a file name under the models directory | restart | 015 |
| `AICORTEX_EMBED_WEIGHTS_URL` | none; required with a local model | the `https` address it is fetched from when absent | restart | 015 |
| `AICORTEX_EMBED_WEIGHTS_SHA256` | none; required with a local model | the file's SHA-256 | restart | 015 |
| `AICORTEX_EMBED_TOKENIZER_FILE` | none; required with a local model | a file name under the models directory | restart | 015 |
| `AICORTEX_EMBED_TOKENIZER_URL` | none; required with a local model | the `https` address it is fetched from when absent | restart | 015 |
| `AICORTEX_EMBED_TOKENIZER_SHA256` | none; required with a local model | the file's SHA-256 | restart | 015 |
| `AICORTEX_EMBED_ENDPOINT` | none; required with `remote` | an `https` address whose host the manifest allows | restart | 015 |

The next five say what a remote provider costs. None is assumed: while one is
absent the cost is unknown, and a re-embedding pass is refused.

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `AICORTEX_EMBED_BYTES_PER_TOKEN` | none: cost unknown | a whole number from 1: the fewest bytes a token stands for | restart | 049 |
| `AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS` | none: cost unknown | a whole number: millionths of the currency for a million tokens | restart | 049 |
| `AICORTEX_EMBED_PRICE_CURRENCY` | none; required with a price | three capital letters, such as `EUR` | restart | 049 |
| `AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS` | none: cost unknown | as the price, and not below it: the most the provider charges | restart | 049 |
| `AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS` | none: cost unknown | a whole number from 0: the tokens each request adds | restart | 049 |

## Sources and searches

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `AICORTEX_INGEST_PUBLIC_ORIGIN` | `quarantine` | `quarantine` holds what a public source delivers for a review; `admit` stores it at once | restart | 030 |
| `AICORTEX_SLACK_SIGNING_SECRET` | none: Slack deliveries are refused | **secret**: the signing secret of the Slack app | restart | 032 |
| `AICORTEX_QUERY_SCRUB_PATTERNS` | none | up to 64 patterns separated by `;`, removed from captured queries. `#` is a digit, `@` a letter, `*` either, and `+` after one means one or more | restart | 040 |

## Source credentials

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `AICORTEX_CREDENTIAL_KEK` | none: no credential can be stored or used | **secret**: 32 bytes in base64, the key that stored credentials are sealed under | restart | 065 |
| `AICORTEX_CREDENTIAL_KEK_PREVIOUS` | none | **secret**: the key it replaced. Set it for a rotation; `serve` then seals again what the old key sealed | restart | 065 |

## The contradiction probe

Only the command `aicortex-eval contradictions` reads this. An instance never does.

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `AICORTEX_JUDGE_KEY` | none: the command does not run | **secret**: the API key of the judge | next command | 040 |

## The instance

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `RAHI_PUBLIC_URL` | none; required | the one address people and clients use; every sign-in address derives from it | restart | rahi://010 |
| `RAHI_LISTEN_ADDR` | `0.0.0.0:8443` | `host:port` that `serve` listens on | restart | rahi://031 |
| `RAHI_DATA_DIR` | `/data` | the directory of the volume | restart | rahi://010 |
| `RAHI_TRUSTED_PROXY_HOPS` | `0` | 0 to 255: how many reverse proxies in front may name the client's address | restart | rahi://010 |
| `RAHI_STATIC_DIR` | none: no static files | a directory that exists | restart | rahi://039 |
| `RAHI_MAX_CONCURRENT_STREAMS` | `4` | a whole number: the open streams one identity may hold | restart | rahi://026 |
| `RAHI_STREAM_DRAIN_TIMEOUT_SECS` | `10` | seconds a stop waits for open streams | restart | rahi://026 |
| `RAHI_DENIAL_DRAIN_TIMEOUT_SECS` | `5` | seconds a stop waits until refused calls are recorded | restart | rahi://035 |
| `RAHI_LEDGER_ARCHIVE_DIR` | `ledger-archive` in the data directory | the directory of the ledger's sealed segments | restart | rahi://014 |
| `RAHI_TRACE_RING_CAPACITY` | `1000` | a whole number: the traces kept in memory | restart | rahi://023 |
| `RAHI_OTLP_ENDPOINT` | none: traces stay in the process | the address traces are also sent to | restart | rahi://010 |

## Sign-in

`RAHI_IDP_REGISTRATION` decides whether a client may register itself:

- `open`: anyone who can reach the instance may register a client. Connecting
  one is then a URL and a sign-in. It never lets anyone sign in as a person.
- `token`: a client also needs the instance's registration token.
- `off`: no client registers itself.

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `RAHI_IDP_REGISTRATION` | `token` | `open`, `token` or `off` | restart | rahi://025, 043 |
| `RAHI_IDP_REGISTRATION_INTERVAL` | `1h` | a whole number from 1 and one of `s`, `m`, `h`, `d`, `w`, `y`: how often one address may register a client while registration is `open` | restart | rahi://062 |
| `RAHI_RAUTHY_MODE` | `required` | `required`: rauthy runs beside the instance. `remote`: it runs elsewhere. `none`: no sign-in at all, for tests | restart | rahi://044 |
| `RAHI_RAUTHY_ADDR` | `127.0.0.1:8080` | the address rauthy listens on | restart | rahi://010 |
| `RAHI_RAUTHY_BIN` | `/usr/local/bin/rauthy` | the path of the rauthy program | restart | rahi://031 |
| `RAHI_RAUTHY_URL` | none; required with `remote` | the `https` address of a remote rauthy | restart | rahi://044 |
| `RAHI_RAUTHY_CA` | none; required with `remote` | a PEM file with the CA of its certificate | restart | rahi://044 |
| `RAHI_RAUTHY_TRUSTED_PROXIES` | none; required for a standalone rauthy | the networks from which it accepts a forwarded client address | restart | rahi://044 |

## The store and a cluster

One node needs none of these.

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `RAHI_HIQLITE_API_ADDR` | `127.0.0.1:8300` | the address of the store's API | restart | rahi://010 |
| `RAHI_HIQLITE_RAFT_ADDR` | `127.0.0.1:8400` | the address of the store's replication | restart | rahi://010 |
| `RAHI_HIQ_NODES` | none: one node | one `<id> <raft address> <API address>` for each node, separated by lines or `;` | restart | rahi://032 |
| `RAHI_HIQ_NODE_ID` | `1`, or the pod's ordinal plus one | this node's id, from 1; it must be among the nodes | restart | rahi://032 |
| `RAHI_POD_INDEX` | none | the pod's ordinal, read when no node id is set | restart | rahi://032 |
| `RAHI_STORE_CLIENT` | `false` | `true` or `1`: a command joins the cluster as a client and starts no node | next command | rahi://032 |
| `RAHI_RAUTHY_HQL_NODES` | none: one node | the nodes of rauthy's own store, written as above | restart | rahi://032 |
| `RAHI_RAUTHY_HQL_LISTEN_ADDR` | `127.0.0.1` | the address rauthy's store listens on; `0.0.0.0` in a cluster | restart | rahi://032 |
| `RAHI_RAUTHY_HQL_RAFT_PORT` | `8100` | the replication port of rauthy's store | restart | rahi://033 |
| `RAHI_RAUTHY_HQL_API_PORT` | `8200` | the API port of rauthy's store | restart | rahi://033 |

## Backup to object storage

`aicortex backup --to s3://bucket/prefix` reads these. A backup to a directory
needs none.

The manifest must let a backup reach the storage. Without that, a backup to a
bucket is refused before anything leaves, and `aicortex preflight` fails. Which
host to name depends on `RAHI_BACKUP_S3_PATH_STYLE`:

- `true`: the host of the endpoint, without its port.
- `false`, the default: `<bucket>.<host of the endpoint>`, or
  `*.<host of the endpoint>` for every bucket there. The endpoint's host alone is
  not enough.

In `apps/aicortex/manifest.toml`, put the host into the `egress` list of
`[resources]`, add these lines, and build again:

```toml
[[capabilities]]
id = "backup-egress"
kind = "http.egress"
resource = "bucket.s3.example.com"

[services.rahi-backup]
capabilities = ["backup-egress"]
```

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `RAHI_BACKUP_S3_ENDPOINT` | none; required for `s3://` | the address of the object storage | next command | rahi://032 |
| `RAHI_BACKUP_S3_REGION` | `us-east-1` | the region's name | next command | rahi://032 |
| `RAHI_BACKUP_S3_ACCESS_KEY` | none; required for `s3://` | **secret**: the access key | next command | rahi://032 |
| `RAHI_BACKUP_S3_SECRET_KEY` | none; required for `s3://` | **secret**: the secret key | next command | rahi://032 |
| `RAHI_BACKUP_S3_PATH_STYLE` | `false` | `true` or `1`: the bucket is part of the path, not of the host name | next command | rahi://032 |

## What a deployment says about itself

These change nothing the instance does. They are recorded or shown, so that a
running instance can be matched to what was deployed.

| Setting | Default | Accepts | While running | Owner |
|---|---|---|---|---|
| `RAHI_ARTIFACT_IMAGE` | none | the image reference with its digest | restart | rahi://040 |
| `RAHI_RAUTHY_IMAGE` | set by the image | the image rauthy was copied from | restart | rahi://040 |
| `RAHI_POD_NAME` | none | the pod's name | restart | rahi://040 |
| `RAHI_DEPLOYMENT_REFS` | none | a JSON object with `build`, `deployment` and `authority`, each optional | next command | rahi://041 |

## What is not in the environment

Some choices belong to one scope or to the data, and are made over the API. They
take effect without a restart:

- which embedding model is active: the operator route `/operator/embedding/activate`
  (015);
- the curation workers, their thresholds and their budget:
  `PUT /api/v1/curation/workers/{worker}` and `PUT /api/v1/curation/budget` (034);
- whether a scope keeps its search queries: `PUT /api/v1/query-capture` (040).

What the instance may reach at all is neither: it is the manifest that is built
into the binary, and `GET /api/v1/status` shows it (041).
