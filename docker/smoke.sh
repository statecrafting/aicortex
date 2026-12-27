#!/usr/bin/env bash
# Starts an image on an empty volume and checks it (spec 043 FR-001, FR-005).
#
#   docker/smoke.sh IMAGE NAME [none|embedded]
#
# 1. The first start: ready, within 90 seconds, and exit code 0 when stopped.
# 2. `preflight` on the volume that start left. It needs the cell stopped and
#    rauthy running, so rauthy is started alone beside it, and registration is
#    `off`, because only the running cell turns it on in rauthy.
#
# Neither container has a network. NAME names the volume and both containers and
# must be unused; the script removes nothing, so what it leaves can be read.
set -euo pipefail

image=${1:?usage: docker/smoke.sh IMAGE NAME [none|embedded]}
name=${2:?usage: docker/smoke.sh IMAGE NAME [none|embedded]}
weights=${3:-none}

fail() { echo "smoke: $*" >&2; exit 1; }

said=$(docker image inspect --format '{{index .Config.Labels "ing.statecraft.aicortex.weights"}}' "$image")
[ "$said" = "$weights" ] || fail "the image says its weights are '$said', not '$weights'"
! docker volume inspect "$name" >/dev/null 2>&1 || fail "the volume $name exists already"

run=(--network none -v "$name:/data" -e RAHI_PUBLIC_URL=http://localhost:8460)

docker run -d --name "$name-start" "${run[@]}" "$image" >/dev/null
# shellcheck disable=SC2016 # expanded in the container
ready='exec 3<>/dev/tcp/127.0.0.1/8443
printf "GET /readyz HTTP/1.0\r\nHost: localhost:8460\r\n\r\n" >&3
read -r _ code _ <&3; [ "$code" = 200 ]'
for _ in $(seq 90); do
  if docker exec "$name-start" bash -c "$ready" 2>/dev/null; then up=yes; break; fi
  sleep 1
done
[ "${up:-no}" = yes ] || { docker logs --tail 40 "$name-start" >&2; fail "not ready after 90 seconds"; }
echo "smoke: ready"
docker stop -t 50 "$name-start" >/dev/null
code=$(docker inspect --format '{{.State.ExitCode}}' "$name-start")
[ "$code" = 0 ] || fail "stopped with exit code $code"
echo "smoke: stopped with exit code 0"

# shellcheck disable=SC2016 # expanded in the container
report=$(docker run --name "$name-preflight" "${run[@]}" -e RAHI_IDP_REGISTRATION=off --entrypoint bash "$image" -c '
  mapfile -t settings < <(grep -vE "^(#|$)" /data/rauthy-env/rauthy.env)
  cd /data/rauthy
  env -i PATH="$PATH" HOME=/data "${settings[@]}" \
    rauthy serve -c /data/rauthy/config.toml >/tmp/rauthy.log 2>&1 &
  for _ in $(seq 60); do
    if (exec 3<>/dev/tcp/127.0.0.1/8080) 2>/dev/null; then up=yes; break; fi
    sleep 1
  done
  if [ "${up:-no}" != yes ]; then
    tail -n 40 /tmp/rauthy.log
    echo "rauthy did not answer within 60 seconds"
    exit 1
  fi
  aicortex preflight; code=$?
  kill %1; wait %1
  exit $code') || { echo "$report"; fail "preflight failed"; }
echo "$report"
if [ "$weights" = embedded ]; then
  grep -q '| provider: local ' <<<"$report" || fail "preflight names no local model"
fi
echo "smoke: preflight passed"
