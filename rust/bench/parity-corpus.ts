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

import { readFile, rm } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { globSync } from 'node:fs'
import { materialize, rustOutcome, typescriptOutcome, writeArtifact } from './parity-harness.ts'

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
  await writeArtifact(root, id, lines)
  const ts = await typescriptOutcome(root, id)
  const rust = rustOutcome(binaryArg, root, id)
  if (ts.ok !== rust.ok || (ts.ok && ts.value !== rust.value)) {
    mismatches.push(`${fixture}\n  typescript: ${ts.value.slice(0, 400)}\n  rust:       ${rust.value.slice(0, 400)}`)
  } else if (ts.ok) accepted += 1
  else rejected += 1
}
await rm(scratch, { recursive: true, force: true })
process.stdout.write(`${JSON.stringify({ fixtures: fixtures.length, agreeAccepted: accepted, agreeRejected: rejected, mismatches: mismatches.length })}\n`)
for (const mismatch of mismatches) process.stdout.write(`MISMATCH ${mismatch}\n`)
process.exitCode = mismatches.length === 0 ? 0 : 1
