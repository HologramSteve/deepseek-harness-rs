# Benchmark results

Measured on 2026-12-15 with `bench/compare.ts`: 4 × Intel Xeon @ 2.30 GHz, Linux, Node v22.23.5, Rust release build. Each cell is the median of 7 fresh processes. Each Session is a synthetic released v0 Session with 500 text deltas per turn. Both implementations produced identical `sessionStats` and `turnOutline` views at every size.

## Current-format open

The v0 Session is migrated to v4 by the TypeScript store and stored with Zstandard; both implementations open the v4 generation.

| Workload | Metric | TypeScript | Rust | Speed-up |
|---|---|---:|---:|---:|
| 200 turns, 1201 events | Open (read + validate) | 40.4 ms | 13.4 ms | 3.0× |
| 200 turns, 1201 events | Projection folds | 6.5 ms | 3.1 ms | 2.1× |
| 200 turns, 1201 events | Open + folds | 47.2 ms | 16.4 ms | 2.9× |
| 200 turns, 1201 events | CPU time (open + folds) | 72.4 ms | 10 ms | 7.2× |
| 200 turns, 1201 events | Process wall time | 342.3 ms | 21 ms | 16.3× |
| 200 turns, 1201 events | Peak RSS | 116.7 MiB | 11 MiB | 10.6× |
| 1000 turns, 6001 events | Open (read + validate) | 174.7 ms | 75.1 ms | 2.3× |
| 1000 turns, 6001 events | Projection folds | 29.1 ms | 21 ms | 1.4× |
| 1000 turns, 6001 events | Open + folds | 204 ms | 97.6 ms | 2.1× |
| 1000 turns, 6001 events | CPU time (open + folds) | 371.6 ms | 90 ms | 4.1× |
| 1000 turns, 6001 events | Process wall time | 586.1 ms | 105 ms | 5.6× |
| 1000 turns, 6001 events | Peak RSS | 153.9 MiB | 23.8 MiB | 6.5× |
| 2000 turns, 12001 events | Open (read + validate) | 254.6 ms | 117.5 ms | 2.2× |
| 2000 turns, 12001 events | Projection folds | 45 ms | 31.2 ms | 1.4× |
| 2000 turns, 12001 events | Open + folds | 291.1 ms | 148.7 ms | 2.0× |
| 2000 turns, 12001 events | CPU time (open + folds) | 497.4 ms | 130 ms | 3.8× |
| 2000 turns, 12001 events | Process wall time | 606.1 ms | 157.8 ms | 3.8× |
| 2000 turns, 12001 events | Peak RSS | 186.1 MiB | 40.2 MiB | 4.6× |

## Open with migration from v0

Both implementations open the released v0 generation itself and migrate it to v4 in memory (`compare.ts … v0`). A v0 log stores each Assistant text delta as its own chunk, so the 2000-turn Session holds 1,274,000 v0 events that migrate to 12,001 v4 events.

| Workload | Metric | TypeScript | Rust | Speed-up |
|---|---|---:|---:|---:|
| 200 turns, 1201 events | Open (read + validate) | 110 ms | 66.7 ms | 1.6× |
| 200 turns, 1201 events | Projection folds | 5.6 ms | 3 ms | 1.9× |
| 200 turns, 1201 events | Open + folds | 115.5 ms | 69.7 ms | 1.7× |
| 200 turns, 1201 events | CPU time (open + folds) | 175.5 ms | 60 ms | 2.9× |
| 200 turns, 1201 events | Process wall time | 418.1 ms | 74.9 ms | 5.6× |
| 200 turns, 1201 events | Peak RSS | 122.4 MiB | 13.7 MiB | 8.9× |
| 1000 turns, 6001 events | Open (read + validate) | 387.9 ms | 356.3 ms | 1.1× |
| 1000 turns, 6001 events | Projection folds | 21.1 ms | 17.7 ms | 1.2× |
| 1000 turns, 6001 events | Open + folds | 407.1 ms | 373.5 ms | 1.1× |
| 1000 turns, 6001 events | CPU time (open + folds) | 691.8 ms | 360 ms | 1.9× |
| 1000 turns, 6001 events | Process wall time | 733 ms | 379.3 ms | 1.9× |
| 1000 turns, 6001 events | Peak RSS | 146.7 MiB | 41.8 MiB | 3.5× |
| 2000 turns, 12001 events | Open (read + validate) | 627.2 ms | 651.6 ms | 1.0× |
| 2000 turns, 12001 events | Projection folds | 47.6 ms | 34.4 ms | 1.4× |
| 2000 turns, 12001 events | Open + folds | 665.7 ms | 686 ms | 1.0× |
| 2000 turns, 12001 events | CPU time (open + folds) | 1079.5 ms | 670 ms | 1.6× |
| 2000 turns, 12001 events | Process wall time | 999.4 ms | 693.8 ms | 1.4× |
| 2000 turns, 12001 events | Peak RSS | 172.3 MiB | 77.1 MiB | 2.2× |

## Reading the numbers

- Open and fold times are measured inside each process, after startup. Process wall time includes startup: for TypeScript that is Node startup plus loading the harness packages from source through tsx, which an installed build would shorten.
- The Rust reader runs on one thread. TypeScript CPU time exceeds its wall time because Node uses helper threads, and its migration decodes rows on a worker thread.
- On the v0 path the Rust migration parses every chunk row into a `serde_json` value and passes it through four stages; it spends about a quarter of its time in allocation and freeing. Running the later stages on a second thread made the 2000-turn v0 open about 35% faster with jemalloc but slower with the system allocator, because each value is then freed on another thread than the one that allocated it; jemalloc in turn made the current-format open about 5% slower and raised its peak RSS by a quarter, so the reader stays single-threaded on the system allocator.
- Both opens run the same validation: row admission, released row decoding, relationship checks, interrupted-turn closers, event validation, and surface replay. The Rust open is read-only and takes no lease.
- Open time in Rust is dominated by full passes over each stored row: the row scan, payload admission, and event validation each walk the Assistant stream once. In sonic-rs a validated skip over a value costs more than parsing it, so the remaining speed-up is limited by the number of passes rather than by the checks themselves.
- Rust projection folds decode each event payload lazily from the stored JSON text, while TypeScript folds reuse objects already parsed during open. Most remaining fold time in Rust is the validated skip over each Assistant stream inside `sessionStats`.
