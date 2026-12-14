# Port tracker

The TypeScript tree has 56 package groups, about 600 packages, and 6 apps. The port goes inside-out: first the data plane every app reads (Session storage, formats, projections), then the agent loop and its tool plugins, then the host services and apps. Each ported crate names its TypeScript source in its module documentation and stays behavior-compatible with it. The recorded-session corpus (`bench/parity-corpus.ts`) is the acceptance check for anything that reads Session logs.

## Status by group

| Group | Status | Notes |
|---|---|---|
| `core/session` | Partial | Format version, known event types, header, and envelope in `dsh-session`. |
| `session/session-persistence-jsonl` | Partial | Read-only open of the current generation, both compressions, with recovery. Missing: writer, lease, append batching, generation migration on open. |
| `session/session-format-v3-to-v4` | Partial | Developer-data and relationship admission. Missing: the validators below. |
| `session/session-projection` | Partial | Fold trait and runner. Missing: registry, cache keys, `session-projection-cache`. |
| `session/session-stats`, `session/session-turn-outline` | Ported | Views match TypeScript on all recorded sessions. |
| `llm/llm` | Partial | Assistant-stream first-token timing only. |
| `session` (other packages) | Not started | `session-format-v0-to-v1` … `v2-to-v3`, `session-persistence-sqlite`, `session-title*`, `session-telemetry*`, checkpoint policy. |
| `core` (other packages) | Not started | `agent-loop`, `agent`, `session-store`, `session-data`, tool registries, system prompt. |
| `llm` (other packages), `context`, `compaction` | Not started | Provider clients and request assembly. |
| `shell`, `fs`, `sandbox`, `subprocess`, `terminal`, `ssh` | Not started | Natural next targets after the loop: they gain most from native code. |
| `host`, `api`, `web`, `boot`, `settings`, `storage` | Not started | Service host and wire APIs. |
| `client`, `experimental`, `apps/*` | Not started | The Web and Desktop UIs. A native port would replace Electron with a Rust shell around the Web client. |
| All other groups | Not started | Plugins (mcp, lsp, skill, subagent, team, workflow, …) follow once the loop and the host exist. |

## Not yet ported inside the Session read path

These checks run during the TypeScript open of a v4 Session and are absent from `dsh-session-persistence-jsonl`:

- message-source validation,
- retired-syntax rejection,
- system-message field checks,
- tool-role result checks,
- fork-result checks,
- subagent catalog facts,
- migration of v0–v3 generations, which the Rust reader currently reports as `MigrationNotPorted`.

## Next steps

1. Finish the read path: the validators above, then the v0→v4 migration chain, so that the Rust reader accepts and rejects exactly what TypeScript does on any stored Session.
2. Port the JSONL writer and lease, then `session-store` and `session-data`.
3. Port `agent-loop` with a provider client from `llm`, keeping the recorded-session snapshots as the end-to-end check.
4. Port the tool plugins and the host, then the CLI app.
