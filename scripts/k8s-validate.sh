#!/usr/bin/env bash
# Renders the Kubernetes manifests and checks them without a cluster (spec 044 B-5).
#
#   scripts/k8s-validate.sh              deploy/k8s as it is shipped
#   scripts/k8s-validate.sh DIRECTORY    a kustomization of your own on top of it
#
# 1. Each object is valid against the API schema of its kind.
# 2. What this deployment rests on holds: see `check`.
# 3. Each rule of `check` refuses a render in which it is broken.
#
# The shipped files must still have the values that an operator sets, and your own
# must have none of them left.
#
# Exit 0 when all holds, 1 when something does not, 3 when a tool is missing or the
# render fails. Needs kubectl or kustomize, and kubeconform, which fetches schemas.
set -euo pipefail
cd "$(dirname "$0")/.."

# The newest API that the schemas are taken from.
kubernetes=1.34.0
mine=${1:-}
dir=${mine:-deploy/k8s}

for tool in kubeconform awk; do
  command -v "$tool" >/dev/null || { echo "k8s-validate: $tool is not installed" >&2; exit 3; }
done
if command -v kustomize >/dev/null; then render=(kustomize build)
elif command -v kubectl >/dev/null; then render=(kubectl kustomize)
else echo "k8s-validate: neither kustomize nor kubectl is installed" >&2; exit 3; fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"${render[@]}" "$dir" > "$tmp/render.yaml" || { echo "k8s-validate: $dir does not render" >&2; exit 3; }

# The object of a kind and a name in a render, or every one of the kind.
object() {
  awk -v kind="$2" -v name="${3:-}" '
    function done() { if (k == kind && (name == "" || n == name)) printf "%s---\n", text; text = k = n = "" }
    /^---$/ { done(); next }
    { text = text $0 "\n" }
    /^kind: / { k = $2 }
    /^  name: / { n = $2 }
    END { done() }' "$1"
}

# The value of an environment variable in an object.
env_value() { awk -v name="$1" '$1 == "-" && $2 == "name:" { on = ($3 == name) } on && $1 == "value:" { gsub(/"/, "", $2); print $2; exit }'; }

# Says what is wrong with a render, a line for each thing.
check() {
  # No pipe ends in `grep -q`: it stops reading, and `pipefail` takes that for a failure.
  local file=$1 set name url host image closed service job role
  set=$(object "$file" StatefulSet aicortex)
  [ -n "$set" ] || { echo "there is no StatefulSet aicortex"; return; }

  grep -q '^  replicas: 1$' <<<"$set" || echo "the StatefulSet has not one replica; more are not supported yet"
  [ "$(grep -c '^        name: ' <<<"$set")" = 1 ] || echo "the pod has not one container"
  ! grep -Eq 'ReadWriteMany|ReadOnlyMany' "$file" || echo "a volume is shared"
  grep -A3 'mountPath: /data/keys$' <<<"$set" | grep -q 'readOnly: true' || echo "the keys are not mounted read-only"
  grep -q 'terminationGracePeriodSeconds: 50$' <<<"$set" || echo "the pod has not 50 seconds to stop"
  [ "$(awk '/^        startupProbe:$/ { on = 1; next } on && !/^          / { exit }
      on && $1 == "failureThreshold:" { n = $2 } on && $1 == "periodSeconds:" { p = $2 }
      END { print n * p }' <<<"$set")" -ge 600 ] || echo "the start has less than ten minutes"
  grep -q 'runAsNonRoot: true' <<<"$set" || echo "the pod may run as root"
  grep -q 'limits:' <<<"$set" || echo "the pod has no memory limit"
  ! grep -q '^kind: Secret$' "$file" || echo "a secret is among the manifests"

  # One origin: the address, the Ingress and its certificate have one host.
  url=$(env_value RAHI_PUBLIC_URL <<<"$set")
  host=${url#https://}
  [ "$host" != "$url" ] || echo "RAHI_PUBLIC_URL is not an https address"
  name=$(object "$file" Ingress | sed -n 's/^  - host: //p; s/^    - \([^ :]*\)$/\1/p' | sort -u)
  [ "$name" = "$host" ] || echo "the Ingress is not for the host of RAHI_PUBLIC_URL"
  case $(env_value RAHI_IDP_REGISTRATION <<<"$set") in
    token | off) ;;
    *) echo "RAHI_IDP_REGISTRATION is neither token nor off on a public address" ;;
  esac

  # What asks for no sign-in stays inside.
  closed=$(object "$file" Ingress aicortex-closed)
  for name in /metrics /binding; do
    grep -q 'denylist-source-range: 0.0.0.0/0,::/0$' <<<"$closed" \
      && grep -A1 "path: $name\$" <<<"$closed" | grep -q 'pathType: Exact' \
      || echo "$name is open to the public address"
  done

  # The monitor finds the one Service that has the port.
  service=$(object "$file" Service aicortex | sed '/^spec:/,$d')
  grep -q 'app.kubernetes.io/name: aicortex$' <<<"$service" || echo "the ServiceMonitor finds no Service"

  # The backup runs in the one pod, and its account reaches no other.
  job=$(object "$file" CronJob aicortex-backup)
  name=$(awk '/^ *- command:$/ { on = 1; next } on && $1 == "-" && NF == 2 { printf "%s ", $2; next } on { exit }' <<<"$job")
  # shellcheck disable=SC2016 # Kubernetes expands it
  [ "$name" = 'kubectl exec aicortex-0 -c aicortex -- aicortex backup --to $(BACKUP_TARGET) ' ] \
    || echo "the backup job does not run the backup in aicortex-0"
  [[ $(env_value BACKUP_TARGET <<<"$job") == s3://* ]] || echo "the backup does not go to a bucket"
  role=$(object "$file" Role aicortex-backup)
  [ "$(grep -A1 'resourceNames:' <<<"$role" | grep -c -- '- aicortex-0$')" = 2 ] \
    && [ "$(grep -c 'resources:' <<<"$role")" = 2 ] \
    && ! grep -q '^kind: ClusterRole' "$file" \
    || echo "the backup's account reaches more than aicortex-0"

  while read -r image; do
    case $image in
      *:latest | *:latest@*) echo "the image $image is no version" ;;
      *@sha256:* | *set-me*) ;;
      *) echo "the image $image has no digest" ;;
    esac
  done < <(sed -n 's/^ *image: //p' "$file")
}

fail=0
say() { echo "k8s-validate: $*"; }

say "$dir"
kubeconform -strict -summary -kubernetes-version "$kubernetes" -skip ServiceMonitor "$tmp/render.yaml" || fail=1
say "a ServiceMonitor has no schema here, so it is not checked against one"

wrong=$(check "$tmp/render.yaml")
[ -z "$wrong" ] || { echo "$wrong"; fail=1; }

unset_values=$(grep -nE 'set-me|example\.com' "$tmp/render.yaml" || true)
if [ -n "$mine" ]; then
  [ -z "$unset_values" ] || { echo "these are still to be set:"; echo "$unset_values"; fail=1; }
  [ "$fail" = 0 ] && say ok
  exit "$fail"
fi
for value in registry.invalid/set-me/aicortex:set-me https://aicortex.example.com s3://set-me/; do
  grep -qF "$value" <<<"$unset_values" || { echo "  the shipped manifests have no longer $value for the operator to set"; fail=1; }
done

# A rule that refuses nothing proves nothing: break each one.
breaks=0
broken() {
  local said=$1
  shift
  sed -E "$@" "$tmp/render.yaml" > "$tmp/broken.yaml"
  breaks=$((breaks + 1))
  if cmp -s "$tmp/render.yaml" "$tmp/broken.yaml"; then echo "  nothing was changed for: $said"; fail=1
  elif [[ $(check "$tmp/broken.yaml") != *"$said"* ]]; then echo "  not refused: $said"; fail=1; fi
}
broken "not one replica" 's/^  replicas: 1$/  replicas: 3/'
broken "not one container" 's/^        name: aicortex$/&\n      - image: x@sha256:0\n        name: other/'
broken "a volume is shared" 's/ReadWriteOnce/ReadWriteMany/'
broken "not mounted read-only" 's/readOnly: true/readOnly: false/'
broken "50 seconds" 's/(terminationGracePeriodSeconds:) 50/\1 30/'
broken "less than ten minutes" 's/(failureThreshold:) 360/\1 18/'
broken "less than ten minutes" '/failureThreshold: 360/d'
broken "run as root" '/runAsNonRoot/d'
broken "memory limit" '/^ *limits:/d'
broken "a secret is among" 's/^kind: ServiceAccount$/kind: Secret/'
broken "not an https address" 's#value: https://#value: http://#'
broken "not for the host" 's/- host: aicortex/- host: other/'
broken "neither token nor off" 's/value: token$/value: open/'
broken "/metrics is open" 's#path: /metrics$#path: /other#'
broken "/binding is open" 's/denylist-source-range/other/'
broken "finds no Service" '/^  labels:$/,/^  name:/s#^(    .*/name:) aicortex$#\1 other#'
broken "does not run the backup" 's/- aicortex-0$/- aicortex-1/'
broken "not go to a bucket" 's#s3://set-me#/data#'
broken "reaches more than aicortex-0" '/^  resourceNames:$/,/^  - aicortex-0$/d'
broken "is no version" 's/aicortex:set-me/aicortex:latest/'
broken "has no digest" 's/@sha256:.*//'
say "$breaks broken renders tried"

[ "$fail" = 0 ] && say ok
exit "$fail"
