# The retrieval evaluation

What spec 040 measures recall with.

- `golden/team/` is the judged corpus: 84 memories of an invented team, 55
  queries, and one judgment per query. `crates/aicortex-eval/src/corpus.rs`
  documents the format.
- `baselines/default.toml` is the last accepted result for the `default`
  profile. `aicortex-eval check` compares a new run with it.

An agent drafted the memories, the queries and the judgments. The owner accepted
the judgments as drafted: 35 on 2026-12-25, and on 2026-12-26 the 20 of the
queries added since, none of which has an answer (040 D-11, D-27). The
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

## Counting contradictions

`contradictions` asks a judge model whether two memories that recall returns for
one query can both hold (040 B-12). It is off: `judge/manifest.toml` names no
host, and the kernel denies every other one. Naming a host is a change for review.
Then, with the embedding model configured as for `run`:

```sh
AICORTEX_JUDGE_KEY=... cargo run --locked -p aicortex-eval -- contradictions \
  --corpus team --sample 20 --host <host> --model <model>
```

This sends memories of the corpus to that host and costs up to 10 calls for each
query, or `k * (k - 1) / 2` with another `--k`. The rate is data, never a gate.

## The baseline

Measured on 2026-12-26: five queries of each kind that has an answer, and 25 that
have none.

| Kind of query | Recall at 5 | Recall at 10 | Recall at 20 | nDCG at 10 |
|---|---|---|---|---|
| exact lookup | 1.00 | 1.00 | 1.00 | 0.90 |
| paraphrase | 0.70 | 0.80 | 1.00 | 0.62 |
| multi-hop | 0.57 | 0.70 | 0.90 | 0.40 |
| temporal preference | 1.00 | 1.00 | 1.00 | 1.00 |
| negation | 0.90 | 1.00 | 1.00 | 0.79 |
| superseded | 1.00 | 1.00 | 1.00 | 1.00 |
| all with an answer | 0.86 | 0.92 | 0.98 | 0.78 |

Three things to know when reading it:

- **Nothing is ever answered with nothing.** The no-answer rate is 0: all 25
  queries that have no answer still returned memories. Recall has no relevance
  floor (040 D-7). This is an open finding about search, not a result to keep.
- **A score does not say whether a memory answers.** It orders the results of one
  query and means nothing across queries. Ten of the 25 have nothing to do with
  the corpus, and their best similarity is low (at most 0.25). But ten name its
  people, boats or places, and theirs (up to 0.72) is often higher than that of a
  question that has an answer. So a cutoff on the best similarity that loses no
  answer leaves 12 of the 25 empty, and one that leaves all 25 empty lowers recall
  at 10 from 0.92 to 0.20. A reader of the results, person or model, has to judge
  whether they answer the question. By the owner's decision of 2026-12-26 there is
  no floor for now.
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

## Confirming a gain on a sealed set

A gain on this corpus is a hypothesis, because the corpus is what recall was tuned
on. A sealed set can confirm it, once (040 B-10). There is no such set yet.

1. Keep the set outside the repository, as `memories.toml`, `queries.toml` and
   `judgments.toml`. `aicortex-eval seal --data <dir>` prints its digest.
2. Write `prereg/<name>.toml`: what is compared, by which metric, and which result
   passes or fails. `crates/aicortex-eval/src/prereg.rs` shows the format. Merge it
   before any run.
3. Run `aicortex-eval confirm <name> --data <dir> --date <YYYY-MM-DD>` with the
   variables that `scripts/eval.sh` sets, on an up-to-date `origin/main`. It appends
   the outcome to the file.
4. Merge that, also when it is a fail. It is the record of the run, and from then on
   the set is development data.

The exit code is 0 for a pass, 1 for a fail or an inconclusive result, and 3 when
the run was refused or nothing was measured.

## A public benchmark

`aicortex-eval external --suite longmemeval --data <file>` measures recall on a file
of LongMemEval (040 B-9), so that a figure can be put beside published ones. You
fetch the file yourself: `external/longmemeval/suite.toml` names its source, its
licence and the digests that are accepted. The report goes to
`target/eval/external-longmemeval.toml`. **Nobody has run it on LongMemEval yet.**

It scores which sessions are found. No model answers a question or judges an answer.
Its nDCG is computed as everywhere here, and LongMemEval computes its own
differently, so compare only the recall figures. The result is no part of `check`
and never becomes a baseline.

`external/miniature/` is three questions written by hand to test the reader. Its
figures mean nothing.
