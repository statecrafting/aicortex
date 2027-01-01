# Deploying aicortex on Kubernetes

The files in `k8s/` run aicortex as one replica behind one address with TLS, with
a nightly backup to object storage. This is the small deployment of spec 044 B-8.

**What has been shown, and what not.** `scripts/k8s-validate.sh` checks the files
without a cluster. They have not run on one yet, and neither has any command on
this page that starts with `kubectl`. On one machine, `docker/compose.yml` and
[operations.md](../docs/operations.md) are the way that has been run.

**More than one replica is not supported.** Do not raise `replicas`: each pod
would be an instance of its own.

## What you need

- Kubernetes with ingress-nginx, a certificate for your host in the Secret
  `aicortex-tls`, and a volume class that gives `ReadWriteOnce`. Another ingress
  controller needs its own annotations in `ingress.yaml`; the second Ingress there
  must keep `/metrics` and `/binding` closed.
- The Prometheus Operator, or a patch that deletes the ServiceMonitor.
- S3-compatible object storage.
- An image of your own. None is published.

## 1. Build the image

The image holds the manifest, which says what the instance may reach. It starts
closed, so a backup to your bucket is refused until you add its host: see "Backup
to object storage" in [configuration.md](../docs/configuration.md). Then build it
as `docker/compose.model.yml` does, with an embedding model, or as
`docker/compose.yml` does, without one. Push it to your registry and note its
digest.

## 2. Make the secrets

`k8s/secret.example.yaml` has the shape of all three. None has a default.

`rahi-keys` is made once, for the address that people will use:

```sh
(umask 077 && docker run --rm --entrypoint aicortex \
  -e RAHI_PUBLIC_URL=https://memory.your.domain \
  <your image> first-boot --export > rahi-keys.yaml)
```

It opens everything: the accounts, the ledger's signature and the backups. Keep it
in your secret store, apart from the backups, and delete this copy. Another address
needs other keys.

Write `aicortex-s3`, and `aicortex-optional` if you use what it turns on, into files
that only you can read, and delete them too once they are applied.

```sh
kubectl create namespace aicortex
kubectl -n aicortex apply -f rahi-keys.yaml -f aicortex-s3.yaml
```

## 3. Set your values

Write a kustomization of your own beside a checkout of this repository. With the
checkout in `aicortex/`:

```yaml
apiVersion: kustomize.config.k8s.io/v1beta1
kind: Kustomization
resources:
  - ../aicortex/deploy/k8s
images:
  - name: registry.invalid/set-me/aicortex
    newName: registry.your.domain/aicortex
    digest: sha256:<the digest of your image>
patches:
  - target: { kind: StatefulSet, name: aicortex }
    patch: |
      - op: test
        path: /spec/template/spec/containers/0/env/0/name
        value: RAHI_PUBLIC_URL
      - op: replace
        path: /spec/template/spec/containers/0/env/0/value
        value: https://memory.your.domain
  - target: { kind: Ingress }
    patch: |
      - op: replace
        path: /spec/rules/0/host
        value: memory.your.domain
      - op: replace
        path: /spec/tls/0/hosts/0
        value: memory.your.domain
  - target: { kind: CronJob, name: aicortex-backup }
    patch: |
      - op: replace
        path: /spec/jobTemplate/spec/template/spec/containers/0/env/0/value
        value: s3://your-bucket/aicortex/
```

Check it. This refuses a value that is still to be set:

```sh
aicortex/scripts/k8s-validate.sh "$PWD/<its directory>"
```

`RAHI_IDP_REGISTRATION` is `token`: a client that registers itself also needs the
instance's registration token. The check refuses `open` on a public address.

## 4. Start it

```sh
kubectl apply -k <its directory>
kubectl -n aicortex rollout status statefulset/aicortex
```

Then follow "First boot" in [operations.md](../docs/operations.md) from step 4, at
your address. The administrator's first password is in `rauthy.json` in
`rahi-keys`; with keys that were supplied the log does not print it.

An upgrade is a new digest and the same two commands. The pod stops before the new
one starts, and its start applies the migrations, so the instance is away for that
time. Take a backup first: there is no other way back.

### When it does not become ready

`kubectl -n aicortex logs aicortex-0` says how far the start came.

- **It is still at work.** The start applies the migrations and verifies the whole
  ledger before it answers, and how long that takes for a large store has not been
  measured. Wait, and do not delete the pod: a stop does not reach a migration, so
  after 50 seconds the pod is killed in the middle of it. Kubernetes does the same
  after 30 minutes. If you expect to need longer, raise `failureThreshold` of the
  `startupProbe` before you start; each one is 5 seconds.
- **It starts again and again, and the log says `did not stop cleanly`.** The pod was
  killed, and the store refuses to open until somebody has looked. No migration is
  half applied: each is recorded in the transaction that applies it. The log names
  the store's directory.
  1. Stop the instance: `kubectl -n aicortex scale statefulset/aicortex --replicas=0`.
  2. Start a pod as in step 3 of [Restore](#restore), with the claim
     `data-aicortex-0`.
  3. In the store's directory, move `state_machine/db` and `state_machine/lock`
     aside. Delete nothing. The store makes them again from its own log.
  4. Delete that pod, and scale to 1. Or restore a backup instead.
- **It starts again and again with another message.** Correct what it names. Rauthy,
  for one, has 60 seconds to answer, and then the start ends by itself.

## Memory, processor and disk

| | Value | Why |
|---|---|---|
| memory, requested | 512 MiB | what the chassis asks for rauthy and a cell in one pod |
| memory, at most | 1 GiB | the chassis's limit. The measured model, potion-base-8M, is a table of about 30 MB that stays in memory |
| processor, requested | 0.25 | the chassis's; there is no limit, so a re-embedding pass may use what is free |
| disk | 10 GiB | the chassis's |

These are the chassis's numbers and no measurement of this product. Watch the pod's
memory after an import and after the model changes, and raise the limit for a larger
model. A pod that is killed for its memory does not start again by itself: see "When
it does not become ready".

## Backup

The job `aicortex-backup` runs `aicortex backup --to` your bucket at 03:15 each
night, in the pod itself. It may run any command there, so it is as trusted as the
instance. How long archives are kept is a rule of your bucket.

The whole decision ledger is in each archive. The chassis can also move old parts
of it into archives of their own; aicortex does not do that, so there are none to
send to the bucket.

## Restore

Into a new namespace, so that the old volume stays as it is. This has not been
rehearsed yet.

1. Create the namespace and apply the same secrets there. `rahi-keys` must be the
   one that the archive was made with.
2. Create the claim `data-aicortex-0`, which the StatefulSet takes over later, with
   the size and access of `volumeClaimTemplates` in `statefulset.yaml`.
3. Start a pod with the image that wrote the archive, as user and group 10001 with
   `fsGroup` 10001, the claim at `/data`, `RAHI_PUBLIC_URL` as before, and
   `sleep infinity` as its command. Do
   **not** mount `rahi-keys`: the restore writes the keys of the archive.
4. Copy the archive and `backup.key` into the pod's `/tmp`, and run

   ```sh
   aicortex restore /tmp/<archive> --key /tmp/backup.key
   ```

5. Delete that pod, and apply your kustomization with the new `namespace`. Sign in,
   and search for something you know is there.

What was erased after the backup was taken is back. Erase it again.

## What to watch

`servicemonitor.yaml` has Prometheus read `/metrics`. Every metric of the product is
in [operations.md](../docs/operations.md). These alerts are worth setting; the
numbers are where to start, and no measurement stands behind them.

| Alert | When |
|---|---|
| work that gave up | `aicortex_embedding_dead_letters + aicortex_extraction_dead_letters > 0` for 10 minutes |
| embedding falls behind | `aicortex_embedding_oldest_pending_age_seconds > 900`, or `aicortex_embedding_pending` growing for an hour |
| recall is slow | `histogram_quantile(0.99, sum by (le, channel) (rate(aicortex_recall_channel_seconds_bucket[10m])))` near the 2 seconds that one recall has for all its channels |
| a recall was cut short | `increase(aicortex_recall_truncated_total[1h]) > 0` |
| a call to an unexpected host | `increase(aicortex_outbound_calls_total{host!~"<the hosts you allowed>"}[1h]) > 0`. An object store that only the backup command reaches does not count here |
| something needs you | `rahi_cell_readiness == 0` for 5 minutes |
| the ledger does not verify | the pod does not become ready. No metric says so: the instance verifies the ledger when it starts and refuses to serve a broken one. Run `aicortex ledger verify` in the pod on a schedule of your own |
| the backup is old | the newest archive in the bucket is older than 26 hours. No metric says so: watch the bucket |
