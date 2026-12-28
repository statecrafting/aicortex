#!/usr/bin/env bash
# spec-dag.sh: the DAG check the coupling gate does not do (spec 001 FR-001).
#
# Reads `spec-spine registry list --json` (a typed CLI read, never the
# .statecraft/derived/ shards) and refuses:
#   - a depends_on target that is not in the corpus,
#   - a depends_on target with a higher or equal ordinal (build order is the
#     ordinal; claude-observatory schedules lowest-numbered-ready),
#   - any cycle, naming the path.
# Exit 0 clean, 1 on a violation, 3 when the read was not performed:
# spec-spine or python3 absent, or a registry document this script does not
# recognise. A shape it cannot read is never reported as a DAG violation.
set -u

# The Makefile names the engine it resolved; a run on its own takes the one on PATH.
engine="${SPEC_SPINE:-spec-spine}"
if ! command -v "$engine" >/dev/null 2>&1; then
  echo "spec-dag: $engine not found (run /setup)" >&2
  exit 3
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "spec-dag: python3 not available" >&2
  exit 3
fi

repo="${1:-.}"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
if ! "$engine" registry list --json --repo "$repo" > "$tmp"; then
  echo "spec-dag: $engine registry list failed (run spec-spine compile first?)" >&2
  exit 3
fi

# The program arrives on stdin (the heredoc), so the registry JSON travels by
# file path, never by the same stream.
python3 - "$tmp" <<'PY'
import json, sys

with open(sys.argv[1], encoding="utf-8") as fh:
    document = json.load(fh)
# spec-spine 0.20.0 wraps every read document in an object carrying its own
# schemaVersion (spec-spine spec 093); before it, this read was a bare array.
# Both shapes are accepted so the check does not depend on which side of the
# pin bump the binary is.
if isinstance(document, dict):
    specs = document.get("items")
    if specs is None:
        print(
            "spec-dag: registry list --json is an object with no `items` member; "
            "this script does not recognise its shape",
            file=sys.stderr,
        )
        sys.exit(3)
else:
    specs = document
deps = {s["id"]: list(s.get("dependsOn") or []) for s in specs}
ordinal = {sid: int(sid[:3]) for sid in deps}
violations = []

for sid, ds in sorted(deps.items()):
    for d in ds:
        if d not in deps:
            violations.append(f"{sid} depends on unknown spec {d}")
        elif ordinal[d] >= ordinal[sid]:
            violations.append(f"{sid} depends on {d}, which is not lower-numbered (build order is the ordinal)")

WHITE, GREY, BLACK = 0, 1, 2
color = {sid: WHITE for sid in deps}
stack = []
cycle = None

def visit(sid):
    global cycle
    color[sid] = GREY
    stack.append(sid)
    for d in deps.get(sid, []):
        if d not in deps:
            continue
        if color[d] == GREY:
            cycle = stack[stack.index(d):] + [d]
            return True
        if color[d] == WHITE and visit(d):
            return True
    stack.pop()
    color[sid] = BLACK
    return False

for sid in sorted(deps, key=lambda s: ordinal[s]):
    if color[sid] == WHITE and visit(sid):
        break

if cycle:
    violations.append("dependency cycle refuses scheduling: " + " -> ".join(cycle))

if violations:
    for v in violations:
        print(f"spec-dag: {v}", file=sys.stderr)
    sys.exit(1)

roots = [s for s, ds in deps.items() if not ds]
print(f"spec-dag: {len(deps)} spec(s), acyclic, every dependency lower-numbered, {len(roots)} root(s)")
PY
