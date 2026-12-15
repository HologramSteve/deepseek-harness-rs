/**
 * TypeScript baseline for the native Session-open port. `generate` writes the session-open benchmark's
 * released-v0 workload and migrates it to the current generation through the production JSONL backend,
 * or with the `v0` source argument leaves only the released-v0 generation, which a read-only open
 * migrates in memory; `measure` times one cold read-only open of that generation plus the `sessionStats` and `turnOutline`
 * projection folds, and prints the timings with both projection values as one JSON line.
 */

import { cpus } from 'node:os'
import { performance } from 'node:perf_hooks'
import { Context } from '@deepseek-ai/cordis'
import { brandString } from '@deepseek-ai/dsh-brand'
import type { SessionId } from '@deepseek-ai/dsh-session'
import PersistedSessionDataService from '@deepseek-ai/dsh-session-data-persisted'
import * as JsonlSessionPersistence from '@deepseek-ai/dsh-session-persistence-jsonl'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import * as SessionStatsPlugin from '@deepseek-ai/dsh-session-stats'
import * as SessionTurnOutlinePlugin from '@deepseek-ai/dsh-session-turn-outline'
import { writeSyntheticReleasedV0Session } from '../../benchmarks/session-open/synthetic-released-v0-session.ts'
import { SYNTHETIC_SESSION_ID } from '../../benchmarks/session-open/session-open.constants.ts'

async function host(root: string): Promise<Context> {
  const ctx = new Context()
  await ctx.plugin(PersistedSessionDataService)
  await ctx.plugin(SessionProjectionRegistry)
  await ctx.plugin(SessionStatsPlugin)
  await ctx.plugin(SessionTurnOutlinePlugin)
  await ctx.plugin(JsonlSessionPersistence, { root, compression: 'zstd' })
  return ctx
}

async function generate(root: string, turns: number, textDeltas: number, source: string): Promise<void> {
  const written = await writeSyntheticReleasedV0Session(root, { turns, textDeltas })
  if (source === 'v0') {
    process.stdout.write(`${JSON.stringify({ events: written.events, logicalBytes: written.logicalBytes })}\n`)
    return
  }
  const ctx = await host(root)
  const data = await ctx.sessionData.open(brandString<SessionId>(SYNTHETIC_SESSION_ID), { mode: 'write' })
  await data.close()
  await ctx.fiber.dispose()
  process.stdout.write(`${JSON.stringify({ events: written.events, logicalBytes: written.logicalBytes })}\n`)
}

async function measure(root: string): Promise<void> {
  const ctx = await host(root)
  const cpuStarted = process.cpuUsage()
  const started = performance.now()
  const data = await ctx.sessionData.open(brandString<SessionId>(SYNTHETIC_SESSION_ID), { mode: 'read' })
  const openMs = performance.now() - started
  const projectionStarted = performance.now()
  const snapshot = ctx.sessionProjections.getProjections(data, ['sessionStats', 'turnOutline'])
  const projectionMs = performance.now() - projectionStarted
  const totalMs = performance.now() - started
  const cpu = process.cpuUsage(cpuStarted)
  const events = data.seq
  await data.close()
  await ctx.fiber.dispose()
  process.stdout.write(`${JSON.stringify({
    impl: 'typescript',
    cpus: cpus().length,
    events,
    openMs,
    projectionMs,
    totalMs,
    cpuMs: (cpu.user + cpu.system) / 1_000,
    peakRssMb: process.resourceUsage().maxRSS / 1024,
    sessionStats: snapshot.values['sessionStats'],
    turnOutline: snapshot.values['turnOutline'],
  })}\n`)
}

const [command, root, turns = '200', textDeltas = '500', source = 'current'] = process.argv.slice(2)
if (root === undefined || !['current', 'v0'].includes(source)) {
  throw new Error('usage: session-open-baseline.ts <generate|measure> <root> [turns] [textDeltas] [current|v0]')
}
if (command === 'generate') await generate(root, Number(turns), Number(textDeltas), source)
else if (command === 'measure') await measure(root)
else throw new Error(`unknown command ${String(command)}`)
