/**
 * Differential parity check between the TypeScript Session read path and the native Rust port.
 * Every recorded snapshot of one format version under `snapshots/` (`session*.v<version>.jsonl`,
 * or `session.jsonl` for v0; version 4 by default, an earlier version to compare the in-memory
 * migration to v4) is materialized as a real Zstandard generation artifact (placeholder ids and cwd bound, dense `seq` and synthetic
 * `time` restored), opened read-only by the production TypeScript backend with the `sessionStats`
 * and `turnOutline` units, and by `dsh-session-open`. Outcomes must agree: both reject, or both
 * accept with identical event counts and projection views.
 *
 * Mode `isolated` (the default) writes each fixture to its own root. Mode `families` writes every
 * fixture of one snapshot directory to a shared root, so that a parent recorded with subagent
 * children is opened next to their artifacts and the migration completes its catalog from them;
 * mode `families-v4-children` does the same with each child taken from its v4 recording, as when
 * a child was migrated before its parent.
 *
 * Usage: node --import tsx/esm rust/bench/parity-corpus.ts <scratch-dir> <dsh-session-open> [0|1|2|3|4] [isolated|families|families-v4-children]
 */

import { readFile, rm } from 'node:fs/promises'
import { basename, dirname, join, resolve } from 'node:path'
import { existsSync } from 'node:fs'
import { fixtures as recordedFixtures, materialize, PARITY_VERSIONS, rustOutcome, typescriptOutcome, writeArtifact } from './parity-harness.ts'

const MODES = ['isolated', 'families', 'families-v4-children']
const [scratchArg, binaryArg, versionArg = '4', mode = 'isolated'] = process.argv.slice(2)
if (scratchArg === undefined || binaryArg === undefined || !PARITY_VERSIONS.includes(versionArg) || !MODES.includes(mode)) {
  throw new Error('usage: parity-corpus.ts <scratch-dir> <dsh-session-open> [0|1|2|3|4] [isolated|families|families-v4-children]')
}
const version = Number(versionArg)
const scratch = resolve(scratchArg)
const repo = resolve(import.meta.dirname, '..', '..')
const fixtures = recordedFixtures(repo, version)
await rm(scratch, { recursive: true, force: true })
let accepted = 0
let rejected = 0
const mismatches: string[] = []

/** Open `id` under `root` with both readers and record the comparison. */
async function compare(label: string, root: string, id: string): Promise<void> {
  const ts = await typescriptOutcome(root, id)
  const rust = rustOutcome(binaryArg as string, root, id)
  if (ts.ok !== rust.ok || (ts.ok && ts.value !== rust.value)) {
    mismatches.push(`${label}\n  typescript: ${ts.value.slice(0, 400)}\n  rust:       ${rust.value.slice(0, 400)}`)
  } else if (ts.ok) accepted += 1
  else rejected += 1
}

/** Whether a materialized header line records a subagent child. */
function isChild(headerLine: string): boolean {
  return (JSON.parse(headerLine) as { origin?: unknown }).origin === 'subagent'
}

let opened = 0
if (mode === 'isolated') {
  for (const [index, fixture] of fixtures.entries()) {
    const { id, lines } = materialize(await readFile(join(repo, fixture), 'utf8'), version)
    const root = join(scratch, String(index))
    await writeArtifact(root, id, lines, version)
    await compare(fixture, root, id)
    opened += 1
  }
} else {
  const families = Map.groupBy(fixtures, fixture => dirname(fixture))
  let index = 0
  for (const [directory, members] of families) {
    const written: { fixture: string; id: string; child: boolean }[] = []
    const root = join(scratch, String(index++))
    for (const fixture of members) {
      let { id, lines } = materialize(await readFile(join(repo, fixture), 'utf8'), version)
      let artifactVersion = version
      const v4 = join(repo, directory, basename(fixture).replace(/(\.v\d)?\.jsonl$/, '.v4.jsonl'))
      if (mode === 'families-v4-children' && isChild(lines[0] as string) && existsSync(v4)) {
        ({ id, lines } = materialize(await readFile(v4, 'utf8'), 4))
        artifactVersion = 4
      }
      await writeArtifact(root, id, lines, artifactVersion)
      written.push({ fixture, id, child: isChild(lines[0] as string) })
    }
    if (!written.some(member => member.child)) continue
    for (const member of written) {
      await compare(`${member.fixture} (${mode})`, root, member.id)
      opened += 1
    }
  }
}
await rm(scratch, { recursive: true, force: true })
process.stdout.write(`${JSON.stringify({ mode, fixtures: fixtures.length, opened, agreeAccepted: accepted, agreeRejected: rejected, mismatches: mismatches.length })}\n`)
for (const mismatch of mismatches) process.stdout.write(`MISMATCH ${mismatch}\n`)
process.exitCode = mismatches.length === 0 ? 0 : 1
