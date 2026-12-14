# DeepSeek Harness in Rust

This workspace is the native Rust port of DeepSeek Harness. The port proceeds package by package from the session data plane outward; [PORTING.md](PORTING.md) tracks what is ported and what is next, and [BENCHMARKS.md](BENCHMARKS.md) records measured results against the TypeScript implementation.

## What runs today

The ported slice opens a current-generation (format v4) JSONL Session read-only and folds the `sessionStats` and `turnOutline` projections.

| Crate | TypeScript source | Role |
|---|---|---|
| `dsh-js-text` | (JavaScript runtime semantics) | UTF-16 lengths and slicing, the `\s` whitespace set, and `JSON.stringify` string and number output, so views serialize byte-for-byte like Node. |
| `dsh-session` | `packages/core/session` | Format version, known event types, the Session header, and the event envelope. |
| `dsh-llm` | `packages/llm/llm/src/assistant-stream.ts` | First-token time of a compact Assistant stream. |
| `dsh-session-projection` | `packages/session/session-projection` | The `ProjectionUnit` trait and the fold that stops at the first apply error. |
| `dsh-session-stats` | `packages/session/session-stats` | The `sessionStats` projection. |
| `dsh-session-turn-outline` | `packages/session/session-turn-outline` | The `turnOutline` projection. |
| `dsh-session-format-v3-to-v4` | `packages/session/session-format-v3-to-v4` | Released v4 admission checks: developer-message data and the relationship lifecycle. |
| `dsh-session-persistence-jsonl` | `packages/session/session-persistence-jsonl` | Storage layout, header parsing, Zstandard frame scanning, row admission, torn-tail recovery, and storage identity checks. |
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

`bench/parity-corpus.ts` materializes every recorded `snapshots/**/session*.v4.jsonl` file as a Zstandard Session, opens each one with the TypeScript host and with the Rust binary, and compares both outcomes: accepted with identical projection views, or rejected by both. Run it from the repository root after `pnpm install` and a release build:

```sh
node --import tsx/esm rust/bench/parity-corpus.ts <scratch-dir> rust/target/release/dsh-session-open
```

The current result is 393 fixtures: 372 accepted by both, 21 rejected by both, 0 mismatches.

## Benchmarks

`bench/compare.ts` generates synthetic released v0 Sessions with `benchmarks/session-open/synthetic-released-v0-session.ts`, migrates each to v4 through the TypeScript store, and runs 7 fresh processes of each implementation per size, checking that the views agree:

```sh
node --import tsx/esm rust/bench/compare.ts <scratch-dir> rust/target/release/dsh-session-open
```

`bench/session-open-baseline.ts` is the TypeScript side (`generate` and `measure` subcommands). Recorded sessions serve only the parity check; timings use synthetic Sessions only.
