/**
 * Benchmark the native Session-open port against the TypeScript implementation.
 *
 * For each workload size this writes the session-open benchmark's synthetic released-v0 Session
 * (`benchmarks/session-open`), migrates it once to the current generation through the production
 * TypeScript backend, verifies that both implementations produce identical event counts and
 * projection views, then runs fresh processes of each implementation and reports medians.
 *
 * Timed endpoint (both sides): cold read-only open of the current generation (locate, read,
 * Zstandard decode, header and row validation, generation-wide relationship validation) followed
 * by the `sessionStats` and `turnOutline` folds. With the `v0` source argument the Session stays a
 * released-v0 generation, and the timed open also covers its in-memory migration to the current
 * format (V0 → V1 → V2 → V3 → V4 stages and validation of the transformed artifact); nothing is
 * published. Process wall time additionally covers runtime
 * start-up and module loading; the TypeScript side runs from source through tsx.
 *
 * Usage: node --import tsx/esm rust/bench/compare.ts <scratch-dir> <dsh-session-open> [samples] [current|v0]
 */

import { execFileSync } from 'node:child_process'
import { cpus } from 'node:os'
import { performance } from 'node:perf_hooks'
import { rm, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'

interface Report {
  readonly impl: string
  readonly events: number
  readonly openMs: number
  readonly projectionMs: number
  readonly totalMs: number
  readonly cpuMs: number
  readonly peakRssMb: number
  readonly sessionStats: unknown
  readonly turnOutline: unknown
}

interface Sample extends Report {
  readonly processMs: number
}

const SHAPES = [
  { turns: 200, textDeltas: 500 },
  { turns: 1_000, textDeltas: 500 },
  { turns: 2_000, textDeltas: 500 },
] as const

const repo = resolve(import.meta.dirname, '..', '..')
const baseline = join(repo, 'rust', 'bench', 'session-open-baseline.ts')

function median(values: readonly number[]): number {
  const sorted = [...values].sort((left, right) => left - right)
  return sorted[Math.floor(sorted.length / 2)] as number
}

function run(command: string, args: readonly string[]): Sample {
  const started = performance.now()
  const stdout = execFileSync(command, args, { cwd: repo, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 })
  const processMs = performance.now() - started
  return { ...(JSON.parse(stdout) as Report), processMs }
}

function summarize(samples: readonly Sample[]) {
  const pick = (key: 'openMs' | 'projectionMs' | 'totalMs' | 'cpuMs' | 'peakRssMb' | 'processMs') =>
    Math.round(median(samples.map(sample => sample[key])) * 10) / 10
  return {
    openMs: pick('openMs'),
    projectionMs: pick('projectionMs'),
    totalMs: pick('totalMs'),
    cpuMs: pick('cpuMs'),
    peakRssMb: pick('peakRssMb'),
    processMs: pick('processMs'),
  }
}

const [scratchArg, binaryArg, samplesArg = '7', source = 'current'] = process.argv.slice(2)
if (scratchArg === undefined || binaryArg === undefined || !['current', 'v0'].includes(source)) {
  throw new Error('usage: compare.ts <scratch-dir> <dsh-session-open> [samples] [current|v0]')
}
const scratch = resolve(scratchArg)
const binary = resolve(binaryArg)
const samples = Number(samplesArg)
const results = []
for (const shape of SHAPES) {
  const root = join(scratch, `turns-${String(shape.turns)}`)
  await rm(root, { recursive: true, force: true })
  const generated = JSON.parse(execFileSync(process.execPath, ['--import', 'tsx/esm', baseline, 'generate', root, String(shape.turns), String(shape.textDeltas), source], { cwd: repo, encoding: 'utf8' })) as { events: number; logicalBytes: number }
  const ts: Sample[] = []
  const rust: Sample[] = []
  for (let index = 0; index < samples; index += 1) {
    ts.push(run(process.execPath, ['--import', 'tsx/esm', baseline, 'measure', root]))
    rust.push(run(binary, [root]))
  }
  const parity = ts.every(sample => JSON.stringify([sample.events, sample.sessionStats, sample.turnOutline])
    === JSON.stringify([rust[0]?.events, rust[0]?.sessionStats, rust[0]?.turnOutline]))
  if (!parity) throw new Error(`parity failure at ${String(shape.turns)} turns`)
  const result = {
    turns: shape.turns,
    releasedV0Events: generated.events,
    currentEvents: rust[0]?.events,
    currentPlaintextMb: Math.round(generated.logicalBytes / 1024 / 1024 * 10) / 10,
    parity,
    typescript: summarize(ts),
    rust: summarize(rust),
  }
  results.push(result)
  process.stderr.write(`${JSON.stringify(result)}\n`)
  await rm(root, { recursive: true, force: true })
}

const ratio = (left: number, right: number): string => `${(left / right).toFixed(1)}×`
const lines = [
  `Source generation: ${source === 'v0' ? 'released v0, migrated in memory on open' : 'current'}.`,
  `Machine: ${String(cpus().length)} × ${cpus()[0]?.model ?? 'unknown CPU'}, Node ${process.version}; ${String(samples)} fresh processes per cell, medians.`,
  '',
  '| Workload | Metric | TypeScript | Rust | Speed-up |',
  '|---|---|---:|---:|---:|',
]
for (const result of results) {
  const label = `${String(result.turns)} turns, ${String(result.currentEvents)} events`
  const rows: ReadonlyArray<readonly [string, number, number, string]> = [
    ['Open (read + validate)', result.typescript.openMs, result.rust.openMs, 'ms'],
    ['Projection folds', result.typescript.projectionMs, result.rust.projectionMs, 'ms'],
    ['Open + folds', result.typescript.totalMs, result.rust.totalMs, 'ms'],
    ['CPU time (open + folds)', result.typescript.cpuMs, result.rust.cpuMs, 'ms'],
    ['Process wall time', result.typescript.processMs, result.rust.processMs, 'ms'],
    ['Peak RSS', result.typescript.peakRssMb, result.rust.peakRssMb, 'MiB'],
  ]
  for (const [metric, ts, rust, unit] of rows) {
    lines.push(`| ${label} | ${metric} | ${String(ts)} ${unit} | ${String(rust)} ${unit} | ${ratio(ts, rust)} |`)
  }
}
const markdown = `${lines.join('\n')}\n`
await writeFile(join(scratch, 'results.json'), `${JSON.stringify(results, null, 2)}\n`)
await writeFile(join(scratch, 'results.md'), markdown)
process.stdout.write(markdown)
