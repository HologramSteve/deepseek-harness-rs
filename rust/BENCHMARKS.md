# Benchmark results

Measured on 2026-12-14 with `bench/compare.ts`: 4 × Intel Xeon @ 2.30 GHz, Linux, Node v22.23.5, Rust release build. Each cell is the median of 7 fresh processes. Each Session is a synthetic released v0 Session with 500 text deltas per turn, migrated to v4 and stored with Zstandard. Both implementations produced identical `sessionStats` and `turnOutline` views at every size.

| Workload | Metric | TypeScript | Rust | Speed-up |
|---|---|---:|---:|---:|
| 200 turns, 1201 events | Open (read + validate) | 54.6 ms | 15.2 ms | 3.6× |
| 200 turns, 1201 events | Projection folds | 9.1 ms | 3.1 ms | 2.9× |
| 200 turns, 1201 events | Open + folds | 63.6 ms | 18.3 ms | 3.5× |
| 200 turns, 1201 events | CPU time (open + folds) | 91.9 ms | 10 ms | 9.2× |
| 200 turns, 1201 events | Process wall time | 409.7 ms | 22.1 ms | 18.5× |
| 200 turns, 1201 events | Peak RSS | 114.9 MiB | 10.8 MiB | 10.6× |
| 1000 turns, 6001 events | Open (read + validate) | 139.3 ms | 68.8 ms | 2.0× |
| 1000 turns, 6001 events | Projection folds | 20.8 ms | 16.5 ms | 1.3× |
| 1000 turns, 6001 events | Open + folds | 160.7 ms | 85.1 ms | 1.9× |
| 1000 turns, 6001 events | CPU time (open + folds) | 293.5 ms | 80 ms | 3.7× |
| 1000 turns, 6001 events | Process wall time | 479.4 ms | 90.1 ms | 5.3× |
| 1000 turns, 6001 events | Peak RSS | 153.4 MiB | 23.6 MiB | 6.5× |
| 2000 turns, 12001 events | Open (read + validate) | 234.7 ms | 136.4 ms | 1.7× |
| 2000 turns, 12001 events | Projection folds | 42.6 ms | 33.3 ms | 1.3× |
| 2000 turns, 12001 events | Open + folds | 281.3 ms | 169.4 ms | 1.7× |
| 2000 turns, 12001 events | CPU time (open + folds) | 518.3 ms | 160 ms | 3.2× |
| 2000 turns, 12001 events | Process wall time | 614.8 ms | 177.5 ms | 3.5× |
| 2000 turns, 12001 events | Peak RSS | 185.9 MiB | 39.9 MiB | 4.7× |

## Reading the numbers

- Open and fold times are measured inside each process, after startup. Process wall time includes startup: for TypeScript that is Node startup plus loading the harness packages from source through tsx, which an installed build would shorten.
- The Rust reader runs on one thread. TypeScript CPU time exceeds its wall time because Node uses helper threads.
- The Rust open does less work than the TypeScript open in two ways: it is read-only and takes no lease, and it does not yet run the validators listed under "Not yet ported" in [PORTING.md](PORTING.md). On the parity corpus those validators changed no outcome.
- Rust projection folds decode each event payload lazily from the stored JSON text, while TypeScript folds reuse objects already parsed during open. Most remaining fold time in Rust is the validated skip over each Assistant stream inside `sessionStats`.
