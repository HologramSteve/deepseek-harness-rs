# DeepSeek Harness in Rust

This workspace is the native Rust port of DeepSeek Harness. The port proceeds package by package from the session data plane outward; [PORTING.md](PORTING.md) tracks what is ported and what is next, and [BENCHMARKS.md](BENCHMARKS.md) records measured results against the TypeScript implementation.

## What runs today

The ported slice opens a format v4 JSONL Session read-only with the same validation as the TypeScript read path, migrates a format v0, v1, v2, or v3 Session to v4 in memory the way the TypeScript reader does on open, and folds the `sessionStats` and `turnOutline` projections.

| Crate | TypeScript source | Role |
|---|---|---|
| `dsh-js-text` | (JavaScript runtime semantics) | UTF-16 lengths and slicing, the `\s` whitespace set, and `JSON.stringify` string and number output, so views serialize byte-for-byte like Node. |
| `dsh-session` | `packages/core/session` | Format version, known event types, the Session header and event envelope, JSON values with `JSON.parse` semantics, event validation (`validation.ts`, `surface.ts`), and interrupted-turn closers (`repair.ts`). |
| `dsh-llm` | `packages/llm/llm/src/assistant-stream.ts` | First-token time of a compact Assistant stream, and the accumulator that packs timed chunks into compact stream records. |
| `dsh-session-projection` | `packages/session/session-projection` | The `ProjectionUnit` trait and the fold that stops at the first apply error. |
| `dsh-session-stats` | `packages/session/session-stats` | The `sessionStats` projection. |
| `dsh-session-turn-outline` | `packages/session/session-turn-outline` | The `turnOutline` projection. |
| `dsh-session-format` | `packages/session/session-format` | JSON guards with `JSON.parse` semantics shared by the released readers and migration stages. |
| `dsh-session-format-v0-to-v1` | `packages/session/session-format-v0-to-v1` | The frozen released payload rules, the v0 payload inventory, v0 and v1 header and payload admission, the v0 and v1 physical codec with packed chunk rows, and the v0 → v1 migration stage (legacy event names, turn reasons, steering and message payloads, generated retry, compaction, and message ids), and the released artifact relationship checks. |
| `dsh-session-format-v1-to-v2` | `packages/session/session-format-v1-to-v2` | The v1 → v2 migration stage: chunk embedding into attempt and message streams, legacy interrupted turns and goal changes, and the inherited-cut marker. |
| `dsh-session-format-v2-to-v3` | `packages/session/session-format-v2-to-v3` | The released v2 and v3 readers (header, structural row admission, canonical event validation, and the decoder with its recovery) the v2 → v3 migration stage, and the released v2 and v3 artifact restores. |
| `dsh-session-format-v3-to-v4` | `packages/session/session-format-v3-to-v4` | Released v4 row admission (developer data, message sources, retired syntax, system messages, tool results, fork results), the generation-wide relationship and catalog checks, and the v3 → v4 migration stage. |
| `dsh-session-persistence-jsonl` | `packages/session/session-persistence-jsonl` | Storage layout, header parsing, Zstandard frame scanning, row admission, released row decoding, torn-tail recovery, storage identity checks, and the in-memory v0 → v1 → v2 → v3 → v4 migration on open, with the parent catalog completed from its child artifacts. |
| `dsh-session-store` | `packages/core/session-store` | Surface replay validation and the message-projection seam. |
| `dsh-compaction-image-offload` | `packages/compaction/compaction-image-offload` | The `image/offload` message projection. |
| `dsh-session-data-persisted` | `packages/core/session-data-persisted` | Read-only open: closers, event validation, and surface replay over a stored log. |
| `dsh-cli` | (benchmark driver) | `dsh-session-open`, which opens one Session, runs both folds, and prints timings and views as one JSON line. |

## Build and test

```sh
cd rust
cargo build --release
cargo test --release
cargo clippy --release --all-targets
```

The workspace requires Rust 1.82 or later. Release builds use fat LTO, one codegen unit, and `panic = "abort"`.

## Parity with TypeScript

`bench/parity-corpus.ts` materializes every recorded `snapshots/**/session*.v4.jsonl` file as a Zstandard Session, opens each one with the TypeScript host and with the Rust binary, and compares both outcomes: accepted with identical projection views, or rejected by both. A third argument of `0`, `1`, `2`, or `3` uses the `session.jsonl` and `session.<n>.jsonl` (v0), `session*.v1.jsonl`, `session*.v2.jsonl`, or `session*.v3.jsonl` files instead, so both implementations migrate each Session on open; packed v1 chunk rows get dense `seq0` and synthetic `time0` fields. For those formats a `{{tools}}` placeholder in a request header is dropped and a list of tool names becomes empty tool schemas, as in the TypeScript v3 → v4 corpus test, because released v2 and v3 headers require schemas. Run it from the repository root after `pnpm install` and a release build:

```sh
node --import tsx/esm rust/bench/parity-corpus.ts <scratch-dir> rust/target/release/dsh-session-open [0|1|2|3|4] [isolated|families|families-v4-children]
```

| Format | Fixtures | Accepted by both | Rejected by both | Mismatches |
|---|---|---|---|---|
| v4 | 393 | 372 | 21 | 0 |
| v3 | 198 | 194 | 4 | 0 |
| v2 | 150 | 141 | 9 | 0 |
| v1 | 1 | 1 | 0 | 0 |
| v0 | 8 | 8 | 0 | 0 |

The default mode writes each fixture to its own root. Mode `families` writes every fixture of one snapshot directory to a shared root and opens each Session of the directories that hold a subagent child, so that a migrating parent completes its catalog from its children's artifacts; mode `families-v4-children` takes each child from its v4 recording instead, as when the child was migrated first. The v3 rejections are parents whose catalog records a child with another creation time or mode than the child's own artifact.

| Format | Mode | Sessions opened | Accepted by both | Rejected by both | Mismatches |
|---|---|---|---|---|---|
| v3 | families | 44 | 25 | 19 | 0 |
| v3 | families-v4-children | 44 | 26 | 18 | 0 |
| v2 | families | 42 | 42 | 0 | 0 |
| v2 | families-v4-children | 42 | 42 | 0 | 0 |
| v0 | families | 3 | 3 | 0 | 0 |
| v0 | families-v4-children | 3 | 3 | 0 | 0 |

`bench/parity-mutations.ts` takes the same corpus and, for each of 84 mutations, rewrites the first and the last row that the mutation applies to, then compares both outcomes on the mutated Session. The mutations cover row admission, released row decoding, event validation, surface replay, JSON string escapes, the v3 → v4 transforms (plugin sources, extension content tags, wrapped tool results, deferred tool definitions), the v2 → v3 transforms (request prompts, PTC renames, message sources, file content, repair ids, feedback events), the v1 → v2 transforms (packed chunk rows and chunk citations), and the v0 → v1 transforms (legacy turn triggers and end reasons, message prefixes, steering, legacy Assistant and tool-result payloads, retry ids, retired event types, and delivery markers); most must be rejected and some must be accepted. Optional arguments limit the number of fixtures and select the format:

```sh
node --import tsx/esm rust/bench/parity-mutations.ts <scratch-dir> rust/target/release/dsh-session-open [max-fixtures|all] [0|1|2|3|4]
```

Over every fixture, the 84 mutations give 39,684 cases at v4, 19,401 at v3, 13,891 at v2, 85 at v1, and 737 at v0, with 0 mismatches in each run.

## Benchmarks

`bench/compare.ts` generates synthetic released v0 Sessions with `benchmarks/session-open/synthetic-released-v0-session.ts`, migrates each to v4 through the TypeScript store, and runs 7 fresh processes of each implementation per size, checking that the views agree:

```sh
node --import tsx/esm rust/bench/compare.ts <scratch-dir> rust/target/release/dsh-session-open [samples] [current|v0]
```

With `v0` as the last argument the Sessions stay released v0 generations, and both implementations migrate them to v4 in memory inside the timed open.

`bench/session-open-baseline.ts` is the TypeScript side (`generate` and `measure` subcommands; `generate` takes `v0` to skip the stored migration). Recorded sessions serve only the parity check; timings use synthetic Sessions only.
