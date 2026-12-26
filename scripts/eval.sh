#!/usr/bin/env bash
# eval.sh: the retrieval evaluation's model, check and trigger (spec 040 B-6).
#
#   eval.sh model             fetch the pinned embedding model if it is not there
#   eval.sh check             compare the judged corpus with the default baseline
#   eval.sh needed BASE HEAD  print true when the change between two commits
#                             touches a file the evaluation answers for
#
# Only `model` uses the network. Both `model` and `check` refuse a file whose
# SHA-256 is not the one pinned below, so a cache is never trusted.
# Exit codes: `check` passes on aicortex-eval's own (0, 1, 3); everything that
# could not be done or read is 3.
set -euo pipefail

NAME=potion-base-8M
REVISION=bf8b056651a2c21b8d2565580b8569da283cab23
SOURCE=https://huggingface.co/minishlab/$NAME/resolve/$REVISION
MODEL_DIR=${AICORTEX_EVAL_MODEL_DIR:-$HOME/.cache/aicortex/models/$NAME/$REVISION}

# In the format of `shasum -c`.
pins() {
  cat <<'PINS'
f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2  model.safetensors
e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50  tokenizer.json
PINS
}

# The specs whose files decide what recall returns (B-6), and this one, whose
# files are the corpus, the baseline and the instrument.
SPECS="015 016 017 018 034 040"

fail() {
  echo "eval: $*" >&2
  exit 3
}

verified() {
  (cd "$MODEL_DIR" 2>/dev/null && pins | shasum -a 256 -c - >/dev/null 2>&1)
}

model() {
  if verified; then
    echo "eval: the model is in $MODEL_DIR"
    return
  fi
  mkdir -p "$MODEL_DIR"
  local digest file
  while read -r digest file; do
    curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 \
      -o "$MODEL_DIR/$file.part" "$SOURCE/$file" || fail "cannot fetch $file"
    echo "$digest  $MODEL_DIR/$file.part" | shasum -a 256 -c - >/dev/null ||
      fail "$file does not have the pinned digest"
    mv "$MODEL_DIR/$file.part" "$MODEL_DIR/$file"
  done < <(pins)
  verified || fail "the model in $MODEL_DIR does not have the pinned digests"
  echo "eval: fetched the model into $MODEL_DIR"
}

pin() {
  pins | awk -v file="$1" '$2 == file { print $1 }'
}

check() {
  verified || fail "no model with the pinned digests in $MODEL_DIR (run: make eval-model)"
  AICORTEX_EMBED_TOKENIZER_SHA256=$(pin tokenizer.json)
  AICORTEX_EMBED_WEIGHTS_SHA256=$(pin model.safetensors)
  export AICORTEX_EMBED_TOKENIZER_SHA256 AICORTEX_EMBED_WEIGHTS_SHA256
  export AICORTEX_EMBED_PROVIDER=local
  export AICORTEX_EMBED_MODELS_DIR="$MODEL_DIR"
  export AICORTEX_EMBED_MODEL="$NAME@$REVISION"
  export AICORTEX_EMBED_DIMS=256 AICORTEX_EMBED_NORMALIZED=true
  export AICORTEX_EMBED_WEIGHTS_FILE=model.safetensors
  export AICORTEX_EMBED_WEIGHTS_URL="$SOURCE/model.safetensors"
  export AICORTEX_EMBED_TOKENIZER_FILE=tokenizer.json
  export AICORTEX_EMBED_TOKENIZER_URL="$SOURCE/tokenizer.json"
  cargo build --locked -p aicortex-eval || fail "the runner does not build"
  cargo run --quiet --locked -p aicortex-eval -- check --corpus team
}

# Ownership is read from the spec-spine index, never from a path pattern. A
# file that a change deletes has lost its claim, but its spec changed with it,
# so the spec's own file counts too.
needed() {
  local changed path owners answer=false
  changed=$(mktemp)
  # shellcheck disable=SC2064  # the name is wanted as it is now
  trap "rm -f '$changed'" EXIT
  git diff --name-only --no-renames -z "$1...$2" >"$changed" ||
    fail "cannot compare $1 and $2"
  while IFS= read -r -d '' path; do
    owners=$(spec-spine index owner --json -- "$path" | python3 -c '
import json, sys
answer = json.load(sys.stdin)
if "owners" not in answer:
    sys.exit(str(answer.get("summary", "spec-spine gave no owners")))
for owner in answer["owners"]:
    print(owner["specId"])') || fail "cannot read who owns $path"
    case $path in specs/*/spec.md) owners+=$'\n'${path#specs/} ;; esac
    for spec in $SPECS; do
      if grep -q "^$spec-" <<<"$owners"; then
        echo "eval: $path belongs to spec $spec" >&2
        answer=true
        break
      fi
    done
  done <"$changed"
  echo "$answer"
}

case "${1:-}:$#" in
  model:1) model ;;
  check:1) check ;;
  needed:3) needed "$2" "$3" ;;
  *) fail "usage: eval.sh model | check | needed BASE HEAD" ;;
esac
