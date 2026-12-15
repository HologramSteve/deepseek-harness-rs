/**
 * Shared pieces of the TypeScript ↔ Rust parity scripts: fixture materialization, artifact
 * writing, and the two open-and-fold outcomes.
 */

import { execFileSync } from 'node:child_process'
import { mkdir, writeFile } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { globSync } from 'node:fs'
import { zstdCompressSync } from 'node:zlib'
import { Context } from '@deepseek-ai/cordis'
import { brandString } from '@deepseek-ai/dsh-brand'
import type { SessionId } from '@deepseek-ai/dsh-session'
import PersistedSessionDataService from '@deepseek-ai/dsh-session-data-persisted'
import * as JsonlSessionPersistence from '@deepseek-ai/dsh-session-persistence-jsonl'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import * as SessionStatsPlugin from '@deepseek-ai/dsh-session-stats'
import * as SessionTurnOutlinePlugin from '@deepseek-ai/dsh-session-turn-outline'
import AgentRegistry from '@deepseek-ai/dsh-agent'
import SessionStore from '@deepseek-ai/dsh-session-store'
import * as ImageOffloadPlugin from '@deepseek-ai/dsh-compaction-image-offload'
import { encodeSegment, projectKey } from '../../packages/session/session-persistence-jsonl/src/format.ts'

const TIME_ZERO = 1_700_000_000_000
/** Working directory bound into every fixture. */
export const CWD = '/work'

/** Result of one open: the projection views when accepted, else the error text. */
export interface Outcome {
  readonly ok: boolean
  readonly value: string
}

/**
 * Bind snapshot placeholders and restore dense `seq` and synthetic `time` fields (`seq0` and `time0`
 * on packed v0 and v1 chunk rows, which advance `seq` by their member count). Released v2 and
 * v3 request headers require tool schemas, so for those generations a `{{tools}}` placeholder is
 * dropped and a list of tool names becomes empty schemas, as in the v3 → v4 corpus test.
 * @param text - recorded `session*.v<version>.jsonl` text.
 * @param version - format version of the recording.
 * @returns the Session id and the header and event lines.
 */
export function materialize(text: string, version = 4): { readonly id: string; readonly lines: string[] } {
  const bound = text.replaceAll(/\{\{session:(\d+)\}\}/g, 'parity-session-$1').replaceAll('{{cwd}}', CWD)
  const [headerLine, ...rows] = bound.split('\n').filter(line => line.length > 0)
  const header = JSON.parse(headerLine as string) as { id: string }
  const lines = [headerLine as string]
  let seq = 0
  for (const row of rows) {
    const event = JSON.parse(row) as Record<string, unknown>
    if (version < 4) bindRequestTools(event)
    const { type, ...rest } = event
    const packed = PACKED_ROW_TYPES.has(type as string)
    const time = typeof event[packed ? 'time0' : 'time'] === 'number' ? event[packed ? 'time0' : 'time'] : TIME_ZERO + seq * 1_000
    lines.push(JSON.stringify(packed ? { type, seq0: seq, time0: time, ...rest } : { type, seq, time, ...rest }))
    seq += packed ? packedLength(event) : 1
  }
  return { id: header.id, lines }
}

/** Released v0 and v1 rows that pack several `assistant/chunk` events. */
const PACKED_ROW_TYPES = new Set(['text-chunks', 'reasoning-chunks', 'tool-call-chunks'])

function packedLength(event: Record<string, unknown>): number {
  const data = event['data'] as Record<string, unknown> | undefined
  const members = data?.[event['type'] === 'tool-call-chunks' ? 'args' : 'texts']
  return Array.isArray(members) ? members.length : 1
}

function bindRequestTools(event: Record<string, unknown>): void {
  const data = event['data'] as Record<string, unknown> | undefined
  const header = data?.['header'] as Record<string, unknown> | undefined
  if (event['type'] !== 'request/header' || typeof header !== 'object' || header === null) return
  if (header['tools'] === '{{tools}}') delete header['tools']
  else if (Array.isArray(header['tools']) && header['tools'].every(tool => typeof tool === 'string')) {
    header['tools'] = header['tools'].map((name: string) => ({ name, description: '', parameters: {} }))
  }
}

/**
 * Open one Session with the production TypeScript backend and fold both projections.
 * @param root - storage root.
 * @param id - Session id.
 * @returns the outcome.
 */
export async function typescriptOutcome(root: string, id: string): Promise<Outcome> {
  const ctx = new Context()
  await ctx.plugin(PersistedSessionDataService)
  await ctx.plugin(SessionProjectionRegistry)
  await ctx.plugin(AgentRegistry)
  await ctx.plugin(SessionStore)
  // Owns the message projection that restoring an `image/offload` event requires.
  await ctx.plugin(ImageOffloadPlugin)
  await ctx.plugin(SessionStatsPlugin)
  await ctx.plugin(SessionTurnOutlinePlugin)
  await ctx.plugin(JsonlSessionPersistence, { root, compression: 'zstd' })
  try {
    const data = await ctx.sessionData.open(brandString<SessionId>(id), { mode: 'read' })
    const snapshot = ctx.sessionProjections.getProjections(data, ['sessionStats', 'turnOutline'])
    const value = JSON.stringify([data.seq, snapshot.values['sessionStats'], snapshot.values['turnOutline'], snapshot.error === undefined])
    await data.close()
    return { ok: true, value }
  } catch (error: unknown) {
    return { ok: false, value: error instanceof Error ? error.message : String(error) }
  } finally {
    await ctx.fiber.dispose()
  }
}

/**
 * Open one Session with `dsh-session-open`.
 * @param binary - path of the Rust binary.
 * @param root - storage root.
 * @param id - Session id.
 * @returns the outcome.
 */
export function rustOutcome(binary: string, root: string, id: string): Outcome {
  try {
    const stdout = execFileSync(binary, [root, id], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] })
    const report = JSON.parse(stdout) as { events: number; sessionStats: unknown; turnOutline: unknown; projectionErrors: number }
    return { ok: true, value: JSON.stringify([report.events, report.sessionStats, report.turnOutline, report.projectionErrors === 0]) }
  } catch (error: unknown) {
    const stderr = (error as { stderr?: string }).stderr ?? String(error)
    return { ok: false, value: stderr.trim() }
  }
}

/**
 * Write one Zstandard generation artifact: the header frame, then one frame of rows.
 * @param root - storage root.
 * @param id - Session id.
 * @param lines - header line followed by event rows.
 * @param version - format version named by the generation filename.
 */
export async function writeArtifact(root: string, id: string, lines: readonly string[], version = 4): Promise<void> {
  const dir = join(root, projectKey(CWD), encodeSegment(id))
  await mkdir(dir, { recursive: true })
  const [header, ...rows] = lines
  const frames = [zstdCompressSync(`${header}\n`)]
  if (rows.length > 0) frames.push(zstdCompressSync(`${rows.join('\n')}\n`))
  await writeFile(join(dir, `${artifactStem(version)}.jsonl.zstd`), Buffer.concat(frames))
}

/** The generation filename stem of `version`: v0 generations carry no version suffix. */
function artifactStem(version: number): string {
  return version === 0 ? 'session' : `session.v${version}`
}

/**
 * Recorded snapshot fixtures of one format version, sorted: `session*.v<version>.jsonl`, or for
 * v0 the unversioned `session.jsonl` and `session.<n>.jsonl`.
 * @param repo - repository root.
 * @param version - the format version, 0 to 4.
 * @returns paths relative to `repo`.
 */
export function fixtures(repo: string, version: number): string[] {
  const name = version === 0 ? /^session(\.\d+)?\.jsonl$/ : new RegExp(`^session.*\\.v${version}\\.jsonl$`)
  return globSync('snapshots/**/session*.jsonl', { cwd: repo }).filter(path => name.test(basename(path))).sort()
}

/** Format versions the parity scripts accept as their version argument. */
export const PARITY_VERSIONS = ['0', '1', '2', '3', '4']
