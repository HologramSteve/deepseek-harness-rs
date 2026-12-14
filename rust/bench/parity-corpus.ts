/**
 * Differential parity check between the TypeScript Session read path and the native Rust port.
 * Every recorded `session*.v4.jsonl` snapshot under `snapshots/` is materialized as a real
 * Zstandard current-generation artifact (placeholder ids and cwd bound, dense `seq` and synthetic
 * `time` restored), opened read-only by the production TypeScript backend with the `sessionStats`
 * and `turnOutline` units, and by `dsh-session-open`. Outcomes must agree: both reject, or both
 * accept with identical event counts and projection views.
 *
 * Usage: node --import tsx/esm rust/bench/parity-corpus.ts <scratch-dir> <dsh-session-open>
 */

import { execFileSync } from 'node:child_process'
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { join, relative, resolve } from 'node:path'
import { zstdCompressSync } from 'node:zlib'
import { globSync } from 'node:fs'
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
const CWD = '/work'

interface Outcome {
  readonly ok: boolean
  readonly value: string
}

function materialize(text: string): { readonly id: string; readonly lines: string[] } {
  const bound = text.replaceAll(/\{\{session:(\d+)\}\}/g, 'parity-session-$1').replaceAll('{{cwd}}', CWD)
  const [headerLine, ...rows] = bound.split('\n').filter(line => line.length > 0)
  const header = JSON.parse(headerLine as string) as { id: string }
  const lines = [headerLine as string]
  rows.forEach((row, seq) => {
    const event = JSON.parse(row) as Record<string, unknown>
    const { type, ...rest } = event
    lines.push(JSON.stringify({ type, seq, time: typeof event['time'] === 'number' ? event['time'] : TIME_ZERO + seq * 1_000, ...rest }))
  })
  return { id: header.id, lines }
}

async function typescriptOutcome(root: string, id: string): Promise<Outcome> {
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

function rustOutcome(binary: string, root: string, id: string): Outcome {
  try {
    const stdout = execFileSync(binary, [root, id], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] })
    const report = JSON.parse(stdout) as { events: number; sessionStats: unknown; turnOutline: unknown; projectionErrors: number }
    return { ok: true, value: JSON.stringify([report.events, report.sessionStats, report.turnOutline, report.projectionErrors === 0]) }
  } catch (error: unknown) {
    const stderr = (error as { stderr?: string }).stderr ?? String(error)
    return { ok: false, value: stderr.trim() }
  }
}

const [scratchArg, binaryArg] = process.argv.slice(2)
if (scratchArg === undefined || binaryArg === undefined) throw new Error('usage: parity-corpus.ts <scratch-dir> <dsh-session-open>')
const scratch = resolve(scratchArg)
const repo = resolve(import.meta.dirname, '..', '..')
const fixtures = globSync('snapshots/**/session*.v4.jsonl', { cwd: repo }).sort()
await rm(scratch, { recursive: true, force: true })
let accepted = 0
let rejected = 0
const mismatches: string[] = []
for (const [index, fixture] of fixtures.entries()) {
  const { id, lines } = materialize(await readFile(join(repo, fixture), 'utf8'))
  const root = join(scratch, String(index))
  const dir = join(root, projectKey(CWD), encodeSegment(id))
  await mkdir(dir, { recursive: true })
  const [header, ...rows] = lines
  const frames = [zstdCompressSync(`${header}\n`)]
  if (rows.length > 0) frames.push(zstdCompressSync(`${rows.join('\n')}\n`))
  await writeFile(join(dir, 'session.v4.jsonl.zstd'), Buffer.concat(frames))
  const ts = await typescriptOutcome(root, id)
  const rust = rustOutcome(binaryArg, root, id)
  if (ts.ok !== rust.ok || (ts.ok && ts.value !== rust.value)) {
    mismatches.push(`${relative(repo, join(repo, fixture))}\n  typescript: ${ts.value.slice(0, 400)}\n  rust:       ${rust.value.slice(0, 400)}`)
  } else if (ts.ok) accepted += 1
  else rejected += 1
}
await rm(scratch, { recursive: true, force: true })
process.stdout.write(`${JSON.stringify({ fixtures: fixtures.length, agreeAccepted: accepted, agreeRejected: rejected, mismatches: mismatches.length })}\n`)
for (const mismatch of mismatches) process.stdout.write(`MISMATCH ${mismatch}\n`)
process.exitCode = mismatches.length === 0 ? 0 : 1
