#!/usr/bin/env bash
# Captures and recalls on an image, end to end (spec 043 AC-2, AC-3, FR-005).
#
#   docker/acceptance.sh compose IMAGE               AC-2: started by both compose files
#   docker/acceptance.sh embedded IMAGE PYTHON       FR-005: with weights, no network
#   docker/acceptance.sh volume IMAGE PYTHON MODEL   AC-3: the default image, no network,
#                                                    the model's files put on the volume
#   docker/acceptance.sh without IMAGE PYTHON        the default image as it is, no network:
#                                                    it must NOT recall by meaning, or the
#                                                    others show nothing
#
# IMAGE is built before. PYTHON is an image with python3: a container without a
# network publishes no port, so the client runs in a second one that shares its
# loopback device. MODEL is the directory with the model's two files. Nothing is
# built or pulled here.
#
# It makes one throwaway instance at a time, every name beginning with
# `aicortex-acceptance`. It refuses to start when such a name exists, and removes
# exactly what it names when it ends, also after a failure or Ctrl-C. Port 8460 must
# be free for `compose`.
set -euo pipefail
set +x
cd "$(dirname "$0")/.."

prefix=aicortex-acceptance
origin=http://localhost:8460
usage='usage: docker/acceptance.sh compose|embedded|volume|without IMAGE [PYTHON [MODEL]]'
run=${1:?$usage}
image=${2:?$usage}
python='' model=''
case "$run" in
  compose) ;;
  embedded | without) python=${3:?$usage} ;;
  volume)
    python=${3:?$usage}
    model=$(cd "${4:?$usage}" && pwd)
    ;;
  *) echo "$usage" >&2; exit 2 ;;
esac

say() { echo "acceptance: $*"; }
fail() { echo "acceptance: $*" >&2; exit 1; }

# What exists under the prefix, one name to a line.
ours() {
  {
    docker ps --all --format '{{.Names}}'
    docker volume ls --format '{{.Name}}'
    docker network ls --format '{{.Name}}'
  } | sed -n "/^$prefix/p"
}

# A setting of the model, from the one place that pins it.
pin() {
  local found
  found=$(sed -n "s/^ *$1: *\"\{0,1\}\([^\"]*\)\"\{0,1\}\$/\1/p" docker/compose.model.yml)
  [ -n "$found" ] || fail "docker/compose.model.yml does not say $1"
  echo "$found"
}

cell=$prefix-cell
client=$prefix-client
copy=$prefix-copy
data=$prefix-data
network=''
if [ "$run" = compose ]; then
  cell=$prefix-aicortex-1
  data=${prefix}_data
  network=${prefix}_default
fi

docker version >/dev/null || fail "Docker does not answer"
for needed in "$image" ${python:+"$python"}; do
  docker image inspect "$needed" >/dev/null 2>&1 || fail "there is no image $needed"
done

# Two runs at once would remove each other's containers.
lock=${TMPDIR:-/tmp}/$prefix.lock
mkdir "$lock" 2>/dev/null || fail "another run holds $lock; remove it if none is running"
trap 'rmdir "$lock"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
there=$(ours) || fail "Docker does not list what exists"
[ -z "$there" ] || fail "these exist already and are not touched: ${there//$'\n'/ }"

work=$(mktemp -d)
clean() {
  code=$?
  trap '' INT TERM HUP
  set +e
  if [ "$code" != 0 ] && docker container inspect "$cell" >/dev/null 2>&1; then
    # Without the lines that hold the first sign-in.
    docker logs --tail 60 "$cell" 2>&1 | grep -v 'rauthy password\|rauthy api token' >&2
  fi
  docker rm --force "$client" "$copy" "$cell" >/dev/null 2>&1
  docker volume rm "$data" >/dev/null 2>&1
  [ -z "$network" ] || docker network rm "$network" >/dev/null 2>&1
  rm -rf "$work"
  rmdir "$lock"
  if ! left=$(ours) || [ -n "$left" ]; then
    echo "acceptance: NOT removed, or not known: ${left//$'\n'/ }" >&2
    [ "$code" != 0 ] || code=1
  fi
  exit "$code"
}
trap clean EXIT

start=(docker run --pull never --detach --name "$cell" --network none
  --volume "$data:/data" -e "RAHI_PUBLIC_URL=$origin" -e RAHI_IDP_REGISTRATION=open)
case "$run" in
  compose)
    printf 'services:\n  aicortex:\n    image: "%s"\n    pull_policy: never\n' "$image" >"$work/image.yml"
    docker compose --project-name "$prefix" -f docker/compose.yml -f docker/compose.model.yml \
      -f "$work/image.yml" up --no-build --detach
    ;;
  embedded | without) "${start[@]}" "$image" >/dev/null ;;
  volume)
    name=$(pin MODEL)
    dims=$(pin MODEL_DIMS)
    weights_url=$(pin WEIGHTS_URL)
    weights=$(pin WEIGHTS_SHA256)
    vocabulary_url=$(pin VOCABULARY_URL)
    vocabulary=$(pin VOCABULARY_SHA256)
    # shellcheck disable=SC2016 # expanded in the container
    docker run --pull never --name "$copy" --network none --volume "$data:/data" \
      --volume "$model:/model:ro" --entrypoint bash "$image" -euc '
        mkdir /data/models
        cp /model/model.safetensors /model/tokenizer.json /data/models/
        cd /data/models
        printf "%s  %s\n" "$1" model.safetensors "$2" tokenizer.json | sha256sum -c -
      ' copy "$weights" "$vocabulary"
    "${start[@]}" \
      -e AICORTEX_EMBED_PROVIDER=local \
      -e "AICORTEX_EMBED_MODEL=$name" \
      -e "AICORTEX_EMBED_DIMS=$dims" \
      -e AICORTEX_EMBED_WEIGHTS_FILE=model.safetensors \
      -e "AICORTEX_EMBED_WEIGHTS_URL=$weights_url" \
      -e "AICORTEX_EMBED_WEIGHTS_SHA256=$weights" \
      -e AICORTEX_EMBED_TOKENIZER_FILE=tokenizer.json \
      -e "AICORTEX_EMBED_TOKENIZER_URL=$vocabulary_url" \
      -e "AICORTEX_EMBED_TOKENIZER_SHA256=$vocabulary" \
      "$image" >/dev/null
    ;;
esac

# shellcheck disable=SC2016 # expanded in the container
ready='exec 3<>/dev/tcp/127.0.0.1/8443
printf "GET /readyz HTTP/1.0\r\nHost: localhost:8460\r\n\r\n" >&3
read -r _ code _ <&3; [ "$code" = 200 ]'
up=no
for _ in $(seq 90); do
  if docker exec "$cell" bash -c "$ready" 2>/dev/null; then up=yes; break; fi
  sleep 1
done
[ "$up" = yes ] || fail "not ready after 90 seconds"
say "ready"

# From the log to the client's standard input: the password is in no argument, no
# variable and no file.
password() { docker logs "$cell" 2>&1 | sed -n 's/^rauthy password: *//p'; }
wait=120 expected=0
if [ "$run" = without ]; then wait=30 expected=3; fi
code=0
if [ "$run" = compose ]; then
  password | python3 -I docker/acceptance_client.py "$origin" 127.0.0.1:8460 "$wait" || code=$?
else
  password | docker run --pull never --interactive --name "$client" --network "container:$cell" \
    --volume "$PWD/docker/acceptance_client.py:/client.py:ro" --entrypoint python3 "$python" \
    -I /client.py "$origin" 127.0.0.1:8443 "$wait" || code=$?
fi
[ "$code" = "$expected" ] || fail "$run: the client ended with $code, not $expected"
say "$run: passed"
