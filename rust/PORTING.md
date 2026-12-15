# Port tracker

The TypeScript tree has 56 package groups, about 600 packages, and 6 apps. The port goes inside-out: first the data plane every app reads (Session storage, formats, projections), then the agent loop and its tool plugins, then the host services and apps. Each ported crate names its TypeScript source in its module documentation and stays behavior-compatible with it. The recorded-session corpus (`bench/parity-corpus.ts`) is the acceptance check for anything that reads Session logs.

## Status by group

| Group | Status | Notes |
|---|---|---|
| `core/session` | Partial | Format version, known event types, header, envelope, event validation, surface metadata, and interrupted-turn closers in `dsh-session`. Missing: event builders, fork seeds, and live-turn recovery. |
| `core/session-store`, `core/session-data-persisted` | Partial | Read-only open with surface replay validation and message projections. Missing: the writable store and Session data APIs. |
| `compaction/compaction-image-offload` | Partial | The `image/offload` message projection. Missing: the compaction plugin. |
| `session/session-persistence-jsonl` | Partial | Read-only open of v4, v3, v2, v1, and v0 generations, both compressions, with recovery; v0 to v3 are migrated in memory, and a migrating parent's catalog is completed from its child artifacts. Missing: writer, lease, append batching, publishing a migrated generation. |
| `session/session-format-v3-to-v4` | Ported | Every check that reads a current-generation log, the V3 → V4 stage, and catalog completion from historical child evidence. |
| `session/session-format-v2-to-v3` | Partial | The V2 and V3 readers (header, row admission, event validation, decoder recovery), the V2 → V3 stage, and the released V2 and V3 artifact restores. Missing: the V3 encoder, which only a V3 writer needs. |
| `session/session-format-v1-to-v2` | Partial | The V1 → V2 stage, in `dsh-session-format-v1-to-v2`; the V2 codec is in `dsh-session-format-v2-to-v3`. Missing: the V2 encoder, which only a V2 writer needs. |
| `session/session-format-v0-to-v1` | Partial | The frozen payload rules, the V0 dispositions, header and payload admission, the V0 and V1 codec, and the V0 → V1 stage, in `dsh-session-format-v0-to-v1`. and the relationship checks of `relationships.ts`. |
| `session/session-format` | Partial | JSON guards in `dsh-session-format`, the chained stream and restore order in `dsh-session-persistence-jsonl`. Missing: the generic catalog and codec registry. |
| `session/session-projection` | Partial | Fold trait and runner. Missing: registry, cache keys, `session-projection-cache`. |
| `session/session-stats`, `session/session-turn-outline` | Ported | Views match TypeScript on all recorded sessions. |
| `llm/llm` | Partial | Assistant-stream first-token timing only. |
| `session` (other packages) | Not started | `session-persistence-sqlite`, `session-title*`, `session-telemetry*`, checkpoint policy. |
| `core` (other packages) | Not started | `agent-loop`, `agent`, tool registries, system prompt. |
| `llm` (other packages), `context`, `compaction` | Not started | Provider clients and request assembly. |
| `shell`, `fs`, `sandbox`, `subprocess`, `terminal`, `ssh` | Not started | Natural next targets after the loop: they gain most from native code. |
| `host`, `api`, `web`, `boot`, `settings`, `storage` | Not started | Service host and wire APIs. |
| `client`, `experimental`, `apps/*` | Not started | The Web and Desktop UIs. A native port would replace Electron with a Rust shell around the Web client. |
| All other groups | Not started | Plugins (mcp, lsp, skill, subagent, team, workflow, …) follow once the loop and the host exist. |

## Not yet ported inside the Session read path

The Rust open of a v4, v3, v2, v1, or v0 Session runs every check of the TypeScript read path, in the same order. It still differs in these ways:

- A child artifact that cannot be restored is reported on stderr; TypeScript sends the same warning to the host logger. The listing check that a child's artifact did not change between listing and publishing compares only the restored header's `id`, `origin`, and `parentSession`, because the Rust reader publishes no migrated generation.
- The v0, v1, v2, and v3 rows are parsed with `serde_json`, which rejects unpaired UTF-16 surrogate escapes, numbers beyond the `f64` range, and nesting deeper than 128 levels; `JSON.parse` accepts all three.
- It opens read-only and takes no lease.
- It installs one message projection, `image/offload`. A log that needs another projection is rejected, as it is by a TypeScript host without that plugin.

## Next steps

1. Port the JSONL writer and lease, then `session-store` and `session-data`.
2. Port `agent-loop` with a provider client from `llm`, keeping the recorded-session snapshots as the end-to-end check.
3. Port the tool plugins and the host, then the CLI app.
