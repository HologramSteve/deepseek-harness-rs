# Benchmark results

Measured on 2026-12-14 with `bench/compare.ts`: 4 × Intel Xeon @ 2.30 GHz, Linux, Node v22.23.5, Rust release build. Each cell is the median of 7 fresh processes. Each Session is a synthetic released v0 Session with 500 text deltas per turn, migrated to v4 and stored with Zstandard. Both implementations produced identical `sessionStats` and `turnOutline` views at every size.

| Workload | Metric | TypeScript | Rust | Speed-up |
|---|---|---:|---:|---:|
| 200 turns, 1201 events | Open (read + validate) | 41.5 ms | 13.1 ms | 3.2× |
| 200 turns, 1201 events | Projection folds | 7 ms | 3.1 ms | 2.3× |
| 200 turns, 1201 events | Open + folds | 48.3 ms | 16.2 ms | 3.0× |
| 200 turns, 1201 events | CPU time (open + folds) | 76.5 ms | 10 ms | 7.7× |
| 200 turns, 1201 events | Process wall time | 340.7 ms | 20.1 ms | 17.0× |
| 200 turns, 1201 events | Peak RSS | 115.1 MiB | 10.7 MiB | 10.8× |
| 1000 turns, 6001 events | Open (read + validate) | 146.6 ms | 59.9 ms | 2.4× |
| 1000 turns, 6001 events | Projection folds | 22.5 ms | 16.1 ms | 1.4× |
| 1000 turns, 6001 events | Open + folds | 173.7 ms | 78.4 ms | 2.2× |
| 1000 turns, 6001 events | CPU time (open + folds) | 309.8 ms | 70 ms | 4.4× |
| 1000 turns, 6001 events | Process wall time | 471.5 ms | 84.3 ms | 5.6× |
| 1000 turns, 6001 events | Peak RSS | 153.6 MiB | 23.5 MiB | 6.5× |
| 2000 turns, 12001 events | Open (read + validate) | 260.4 ms | 117.3 ms | 2.2× |
| 2000 turns, 12001 events | Projection folds | 52.5 ms | 33.4 ms | 1.6× |
| 2000 turns, 12001 events | Open + folds | 310.6 ms | 152.9 ms | 2.0× |
| 2000 turns, 12001 events | CPU time (open + folds) | 565.7 ms | 140 ms | 4.0× |
| 2000 turns, 12001 events | Process wall time | 640.4 ms | 160.2 ms | 4.0× |
| 2000 turns, 12001 events | Peak RSS | 186.1 MiB | 39.8 MiB | 4.7× |

## Reading the numbers

- Open and fold times are measured inside each process, after startup. Process wall time includes startup: for TypeScript that is Node startup plus loading the harness packages from source through tsx, which an installed build would shorten.
- The Rust reader runs on one thread. TypeScript CPU time exceeds its wall time because Node uses helper threads.
- Both opens run the same validation: row admission, released row decoding, relationship checks, interrupted-turn closers, event validation, and surface replay. The Rust open is read-only and takes no lease.
- Open time in Rust is dominated by full passes over each stored row: the row scan, payload admission, and event validation each walk the Assistant stream once. In sonic-rs a validated skip over a value costs more than parsing it, so the remaining speed-up is limited by the number of passes rather than by the checks themselves.
- Rust projection folds decode each event payload lazily from the stored JSON text, while TypeScript folds reuse objects already parsed during open. Most remaining fold time in Rust is the validated skip over each Assistant stream inside `sessionStats`.
