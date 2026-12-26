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

```sh
make eval-model   # once: fetches the embedding model
make eval         # compares a new run with the baseline
```

The model is `minishlab/potion-base-8M` from Hugging Face. `scripts/eval.sh` pins
its revision and the SHA-256 digests of its two files, and both targets refuse
any other file. `make eval` uses no network. The model is kept under
`~/.cache/aicortex/models/`; set `AICORTEX_EVAL_MODEL_DIR` to keep it elsewhere.
The exit code is 0 for a pass, 1 for a regression or a run over its time budget,
and 3 when nothing was measured; `make` prints that code and exits with its own.

In CI, `.github/workflows/eval.yml` does the same for a change to a file that
specs 015, 016, 017, 018, 034 or 040 claim, and once a week. It is advisory for
now (040 D-23).

The runner itself is `cargo run --locked -p aicortex-eval`, configured by the
variables that `scripts/eval.sh` sets.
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

## After a curation cycle

`cycle --corpus team`, with the same variables, measures recall before and after a
full curation cycle (spec 034, 040 AC-5) and writes `curation.toml`. It exits 1
when recall at 5, 10 or 20 fell. A memory that was merged or split counts as found
when what replaced it is returned.

Measured on 2026-12-25: 0.86, 0.92 and 0.98, before and after. **The cycle retired
nothing on this corpus,** because no two memories say the same and none is long
enough to split. So the result shows that curation did no harm here, and little
more.
