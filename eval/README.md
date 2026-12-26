# The retrieval evaluation

What spec 040 measures recall with.

- `golden/team/` is the judged corpus: 84 memories of an invented team, 35
  queries, and one judgment per query. `crates/aicortex-eval/src/corpus.rs`
  documents the format.
- `baselines/default.toml` is the last accepted result for the `default`
  profile. `aicortex-eval check` compares a new run with it.

An agent drafted the memories, the queries and the judgments. The owner reviewed
all 35 judgments on 2026-12-25 and accepted them as drafted (040 D-11). The
people, companies and places in the memories are invented or used fictitiously.

## Running it

The runner needs a local embedding model and downloads nothing. The baseline was
measured with `minishlab/potion-base-8M` from Hugging Face, revision
`bf8b056651a2c21b8d2565580b8569da283cab23`. Put its `model.safetensors` and
`tokenizer.json` in one directory. These are their SHA-256 digests; compare them
before a run, because the commands below take the digest of whatever is there.

| File | SHA-256 |
|---|---|
| `model.safetensors` | f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2 |
| `tokenizer.json` | e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50 |

Then:

```sh
R=bf8b056651a2c21b8d2565580b8569da283cab23
D=/path/to/the/model
U=https://huggingface.co/minishlab/potion-base-8M/resolve/$R
export AICORTEX_EMBED_PROVIDER=local AICORTEX_EMBED_MODELS_DIR=$D
export AICORTEX_EMBED_MODEL=potion-base-8M@$R
export AICORTEX_EMBED_DIMS=256 AICORTEX_EMBED_NORMALIZED=true
export AICORTEX_EMBED_WEIGHTS_FILE=model.safetensors
export AICORTEX_EMBED_WEIGHTS_URL=$U/model.safetensors
export AICORTEX_EMBED_WEIGHTS_SHA256=$(shasum -a 256 "$D/model.safetensors" | cut -d" " -f1)
export AICORTEX_EMBED_TOKENIZER_FILE=tokenizer.json
export AICORTEX_EMBED_TOKENIZER_URL=$U/tokenizer.json
export AICORTEX_EMBED_TOKENIZER_SHA256=$(shasum -a 256 "$D/tokenizer.json" | cut -d" " -f1)
cargo run --locked -p aicortex-eval -- check --corpus team
```

`run` writes the reports without judging them, and `baseline` prints a new
baseline. Accepting one is a person's edit of the file (040 D-21).

## The first baseline

Measured on 2026-12-25, five queries of each kind.

| Kind of query | Recall at 5 | Recall at 10 | Recall at 20 | nDCG at 10 |
|---|---|---|---|---|
| exact lookup | 1.00 | 1.00 | 1.00 | 0.90 |
| paraphrase | 0.70 | 0.80 | 1.00 | 0.62 |
| multi-hop | 0.57 | 0.70 | 0.90 | 0.40 |
| temporal preference | 1.00 | 1.00 | 1.00 | 1.00 |
| negation | 0.90 | 1.00 | 1.00 | 0.79 |
| superseded | 1.00 | 1.00 | 1.00 | 1.00 |
| all with an answer | 0.86 | 0.92 | 0.98 | 0.78 |

Two things to know when reading it:

- **Nothing is ever answered with nothing.** The no-answer rate is 0: all five
  queries that have no answer still returned memories. Recall has no relevance
  floor (040 D-7). This is an open finding about search, not a result to keep.
- **The corpus is small.** One query is a fifth of its kind, so a kind can move by
  0.20 because of a single query. Read the values of each query, not only the
  means.

## The evidence units

The quality report also says what each evidence unit of spec 025 costs (040 AC-4):
the means are in `[evidence]`, and each query has its own table. `tokens` is the
whole payload in the units of the shipped counter, and `recall` is the share of
the relevant memories that is in it.

| Unit | Tokens per query | Results | Recall |
|---|---|---|---|
| `chunk` | 3122 | 20 | 0.98 |
| `window` | 3122 | 20 | 0.98 |
| `record` | 3122 | 20 | 0.98 |
| `auto` | 3122 | 20 | 0.98 |

**They are equal because of the corpus.** Its longest memory is 118 bytes, so every
memory is one chunk, and none is a turn of a conversation. This table is no reason
to keep or to change the default. That needs long memories and conversations in
the corpus first. `memories.toml` can already name the turn a memory is.
