/**
 * Differential parity check between the TypeScript Session read path and the native Rust port.
 * Every recorded snapshot of one format version under `snapshots/` (`session*.v<version>.jsonl`,
 * or `session.jsonl` for v0; version 4 by default, an earlier version to compare the in-memory
 * migration to v4) is materialized as a real Zstandard generation artifact (placeholder ids and cwd bound, dense `seq` and synthetic
 * `time` restored), opened read-only by the production TypeScript backend with the `sessionStats`
 * and `turnOutline` units, and by `dsh-session-open`. Outcomes must agree: both reject, or both
 * accept with identical event counts and projection views.
 *
 * Usage: node --import tsx/esm rust/bench/parity-corpus.ts <scratch-dir> <dsh-session-open> [0|1|2|3|4]
 */

import { readFile, rm } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { globSync } from 'node:fs'
import { fixtureGlob, materialize, PARITY_VERSIONS, rustOutcome, typescriptOutcome, writeArtifact } from './parity-harness.ts'

const [scratchArg, binaryArg, versionArg = '4'] = process.argv.slice(2)
if (scratchArg === undefined || binaryArg === undefined || !PARITY_VERSIONS.includes(versionArg)) {
  throw new Error('usage: parity-corpus.ts <scratch-dir> <dsh-session-open> [0|1|2|3|4]')
}
const version = Number(versionArg)
const scratch = resolve(scratchArg)
const repo = resolve(import.meta.dirname, '..', '..')
const fixtures = globSync(fixtureGlob(version), { cwd: repo }).sort()
await rm(scratch, { recursive: true, force: true })
let accepted = 0
let rejected = 0
const mismatches: string[] = []
for (const [index, fixture] of fixtures.entries()) {
  const { id, lines } = materialize(await readFile(join(repo, fixture), 'utf8'), version)
  const root = join(scratch, String(index))
  await writeArtifact(root, id, lines, version)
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
