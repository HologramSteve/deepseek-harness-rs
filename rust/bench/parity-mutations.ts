/**
 * Mutation parity between the TypeScript Session read path and the native Rust port. Each
 * recorded `session*.v<version>.jsonl` snapshot (version 4 by default, or 3 to exercise the
 * in-memory v3 → v4 migration) is materialized as in `parity-corpus.ts`; every mutation
 * below that applies to it rewrites one row (the first or the last matching row) and both
 * implementations open the result. Outcomes must agree: both reject, or both accept with
 * identical projection views. Mutations cover row admission, released row decoding, and
 * generation-wide checks, plus rewrites that both must accept, including JSON string escapes
 * that `JSON.stringify` never emits.
 *
 * Usage: node --import tsx/esm rust/bench/parity-mutations.ts <scratch-dir> <dsh-session-open> [max-fixtures|all] [0|1|2|3|4]
 */

import { readFile, rm } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { globSync } from 'node:fs'
import { fixtureGlob, materialize, PARITY_VERSIONS, rustOutcome, typescriptOutcome, writeArtifact } from './parity-harness.ts'

type Row = Record<string, unknown> & { type: string; seq: number; data?: unknown }
type Json = Record<string, unknown>

interface Mutation {
  readonly name: string
  /** Rows the mutation applies to. */
  readonly applies: (row: Row) => boolean
  /** Rewrite one row in place. */
  readonly apply: (row: Row) => void
  /** Rewrite the serialized row, for encodings that `JSON.stringify` never produces. */
  readonly rewrite?: (line: string) => string
}

function object(value: unknown): Json | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value) ? value as Json : undefined
}

function message(row: Row): Json | undefined {
  const data = object(row.data)
  return row.type === 'user/message' ? data : object(data?.['message'])
}

/** `encodeSeqRanges` of the released V2 codec. */
function encodeRanges(values: readonly number[]): unknown[] {
  const output: unknown[] = []
  for (let index = 0; index < values.length;) {
    const start = values[index] as number
    let end = start
    while (index + 1 < values.length && values[index + 1] === end + 1) {
      index += 1
      end += 1
    }
    output.push(end - start >= 2 ? [start, end] : start)
    if (end - start === 1) output.push(end)
    index += 1
  }
  return output
}

const PACKED_TYPES = new Set(['text-chunks', 'reasoning-chunks', 'tool-call-chunks'])
const MESSAGE_TYPES = new Set(['user/message', 'system/message', 'assistant/message', 'tool/result', 'developer/message'])

const MUTATIONS: readonly Mutation[] = [
  {
    name: 'plugin source',
    applies: row => MESSAGE_TYPES.has(row.type) && message(row) !== undefined,
    apply: (row) => { (message(row) as Json)['source'] = { kind: 'plugin', plugin: 'compact' } },
  },
  {
    name: 'missing message source',
    applies: row => MESSAGE_TYPES.has(row.type) && message(row) !== undefined,
    apply: (row) => { delete (message(row) as Json)['source'] },
  },
  {
    name: 'retired header.system',
    applies: row => row.type === 'request/header' && object(object(row.data)?.['header']) !== undefined,
    apply: (row) => { (object(object(row.data)?.['header']) as Json)['system'] = 'retired' },
  },
  {
    name: 'tool-result wrapper in user content',
    applies: row => row.type === 'user/message' && Array.isArray(object(row.data)?.['content']),
    apply: (row) => { ((object(row.data) as Json)['content'] as unknown[]).push({ type: 'tool-result', toolCallId: 'x', content: [] }) },
  },
  {
    name: 'tool-result wrapper in stream',
    applies: row => row.type === 'assistant/message' && Array.isArray(object(row.data)?.['stream']),
    apply: (row) => {
      ((object(row.data) as Json)['stream'] as unknown[]).unshift({ type: 'chunk', time: 0, chunk: { type: 'block-start', index: 9, blockType: 'tool-result' } })
    },
  },
  {
    name: 'system message zero turn',
    applies: row => row.type === 'system/message',
    apply: (row) => { (object(row.data) as Json)['turn'] = 0 },
  },
  {
    name: 'system message user role',
    applies: row => row.type === 'system/message',
    apply: (row) => { (message(row) as Json)['role'] = 'user' },
  },
  {
    name: 'system message unknown block',
    applies: row => row.type === 'system/message' && Array.isArray(message(row)?.['content']),
    apply: (row) => { ((message(row) as Json)['content'] as unknown[]).push({ type: 'plugin:note', value: 1 }) },
  },
  {
    name: 'tool result user role',
    applies: row => row.type === 'tool/result',
    apply: (row) => { (message(row) as Json)['role'] = 'user' },
  },
  {
    name: 'tool result string isError',
    applies: row => row.type === 'tool/result',
    apply: (row) => { (message(row) as Json)['isError'] = 'yes' },
  },
  {
    name: 'tool result error metadata without isError',
    applies: row => row.type === 'tool/result' && message(row)?.['isError'] !== true,
    apply: (row) => { (object(row.data) as Json)['error'] = { code: 'X' } },
  },
  {
    name: 'tool result mismatched toolCallId',
    applies: row => row.type === 'tool/result',
    apply: (row) => { (message(row) as Json)['toolCallId'] = 'other-call' },
  },
  {
    name: 'retired code dispatch type',
    applies: row => row.type === 'step/start',
    apply: (row) => { row.type = 'tool/code-dispatch' },
  },
  {
    name: 'ignorable retired code dispatch',
    applies: row => row.type === 'step/start',
    apply: (row) => { row.type = 'tool/code-dispatch'; row['ignorable'] = true },
  },
  {
    name: 'unexpected envelope field',
    applies: () => true,
    apply: (row) => { row['note'] = 1 },
  },
  {
    name: 'missing data',
    applies: () => true,
    apply: (row) => { delete row.data },
  },
  {
    name: 'ignorable false',
    applies: () => true,
    apply: (row) => { row['ignorable'] = false },
  },
  {
    name: 'fractional time',
    applies: () => true,
    apply: (row) => { row['time'] = 1.5 },
  },
  {
    name: 'string seq',
    applies: () => true,
    apply: (row) => { row.seq = String(row.seq) as unknown as number },
  },
  {
    name: 'source range exceeding its seq',
    applies: row => Array.isArray(row['sourceEventSeqs']),
    apply: (row) => { row['sourceEventSeqs'] = [[0, row.seq]] },
  },
  {
    name: 'range-encoded sources',
    applies: row => Array.isArray(row['sourceEventSeqs']) && (row['sourceEventSeqs'] as unknown[]).length >= 3,
    apply: (row) => { row['sourceEventSeqs'] = encodeRanges(row['sourceEventSeqs'] as number[]) },
  },
  {
    name: 'end-seed scalar data',
    applies: row => row.type === 'session/end-seed',
    apply: (row) => { row.data = 1 },
  },
  {
    name: 'message without id',
    applies: row => MESSAGE_TYPES.has(row.type) && message(row) !== undefined,
    apply: (row) => { delete (message(row) as Json)['id'] },
  },
  {
    name: 'assistant source without model',
    applies: row => row.type === 'assistant/message' && object(message(row)?.['source']) !== undefined,
    apply: (row) => { delete (object((message(row) as Json)['source']) as Json)['model'] },
  },
  {
    name: 'assistant stream not an array',
    applies: row => row.type === 'assistant/message',
    apply: (row) => { (object(row.data) as Json)['stream'] = {} },
  },
  {
    name: 'request header invalid reason',
    applies: row => row.type === 'request/header',
    apply: (row) => { (object(row.data) as Json)['reason'] = 'later' },
  },
  {
    name: 'request header without model',
    applies: row => row.type === 'request/header' && object(object(object(row.data)?.['header'])?.['config']) !== undefined,
    apply: (row) => { delete (object(object(object(row.data)?.['header'])?.['config']) as Json)['model'] },
  },
  {
    name: 'request header unknown adapter default',
    applies: row => row.type === 'request/header' && object(object(row.data)?.['header']) !== undefined,
    apply: (row) => { (object(object(row.data)?.['header']) as Json)['adapterDefaults'] = { temperature: true } },
  },
  {
    name: 'request header empty tools',
    applies: row => row.type === 'request/header' && object(object(row.data)?.['header']) !== undefined,
    apply: (row) => { (object(object(row.data)?.['header']) as Json)['tools'] = [] },
  },
  {
    name: 'message without surfaceOp',
    applies: row => MESSAGE_TYPES.has(row.type),
    apply: (row) => { delete row['surfaceOp'] },
  },
  {
    name: 'surfaceOp on a log-only event',
    applies: row => row.type === 'turn/start',
    apply: (row) => { row['surfaceOp'] = 'append' },
  },
  {
    name: 'replace op with extra key',
    applies: row => object(row['surfaceOp']) !== undefined,
    apply: (row) => { (object(row['surfaceOp']) as Json)['note'] = 1 },
  },
  {
    name: 'assistant sourceEventSeqs',
    applies: row => row.type === 'assistant/message' && row.seq > 0,
    apply: (row) => { row['sourceEventSeqs'] = [0] },
  },
  {
    name: 'system section index out of range',
    applies: row => row.type === 'system/message' && Array.isArray(object(message(row)?.['source'])?.['sections']),
    apply: (row) => {
      const sections = (object((message(row) as Json)['source']) as Json)['sections'] as Json[]
      sections.push({ name: 'extra-section', state: 'active', order: 0, contentIndex: 999 })
    },
  },
  {
    name: 'image offload missing image',
    applies: row => row.type === 'image/offload',
    apply: (row) => { (((object(row.data) as Json)['targets'] as Json[])[0] as Json)['imageIndexes'] = [999] },
  },
  {
    name: 'tool result replacement changes metadata',
    applies: row => row.type === 'tool/result' && object(row['surfaceOp']) !== undefined,
    apply: (row) => { (object(row.data) as Json)['note'] = 1 },
  },
  {
    name: 'escaped message id',
    applies: row => MESSAGE_TYPES.has(row.type) && typeof message(row)?.['id'] === 'string',
    apply: (row) => { const target = message(row) as Json; target['id'] = `${String(target['id'])}\n"` },
  },
  {
    name: 'unicode-escaped surfaceOp',
    applies: row => row['surfaceOp'] === 'append',
    apply: () => {},
    rewrite: line => line.replace('"surfaceOp":"append"', '"surfaceOp":"app\\u0065nd"'),
  },
  {
    name: 'escaped event type',
    applies: () => true,
    apply: () => {},
    rewrite: line => line.replace(/^\{"type":"([^"]*)\//, '{"type":"$1\\/'),
  },
  {
    name: 'unicode-escaped source kind',
    applies: row => MESSAGE_TYPES.has(row.type) && typeof object(message(row)?.['source'])?.['kind'] === 'string',
    apply: () => {},
    rewrite: line => line.replace(/"source":\{"kind":"(.)/, (_, first: string) => `"source":{"kind":"\\u${first.charCodeAt(0).toString(16).padStart(4, '0')}`),
  },
  {
    name: 'unlisted plugin source with metadata',
    applies: row => MESSAGE_TYPES.has(row.type) && message(row) !== undefined,
    apply: (row) => { (message(row) as Json)['source'] = { kind: 'plugin', plugin: 'vendor-plugin', note: 1 } },
  },
  {
    name: 'system prompt plugin source',
    applies: row => MESSAGE_TYPES.has(row.type) && message(row) !== undefined,
    apply: (row) => { (message(row) as Json)['source'] = { kind: 'plugin', plugin: '@deepseek-ai/dsh-system-prompt' } },
  },
  {
    name: 'unknown content block',
    applies: row => MESSAGE_TYPES.has(row.type) && Array.isArray(message(row)?.['content']),
    apply: (row) => { ((message(row) as Json)['content'] as unknown[]).push({ type: 'vendor-block', value: 1 }) },
  },
  {
    name: 'unknown stream block type',
    applies: row => row.type === 'assistant/message' && Array.isArray(object(row.data)?.['stream']),
    apply: (row) => {
      ((object(row.data) as Json)['stream'] as unknown[]).unshift({ type: 'chunk', time: 0, chunk: { type: 'block-start', index: 9, blockType: 'vendor-block' } })
    },
  },
  {
    name: 'wrapped tool result mismatched call',
    applies: row => row.type === 'tool/result' && object((message(row)?.['content'] as unknown[] | undefined)?.[0]) !== undefined,
    apply: (row) => { (object(((message(row) as Json)['content'] as unknown[])[0]) as Json)['toolCallId'] = 'other-call' },
  },
  {
    name: 'wrapped tool result nested wrapper',
    applies: row => row.type === 'tool/result' && Array.isArray(object((message(row)?.['content'] as unknown[] | undefined)?.[0])?.['content']),
    apply: (row) => {
      const wrapper = object(((message(row) as Json)['content'] as unknown[])[0]) as Json
      ;(wrapper['content'] as unknown[]).push({ type: 'tool-result', toolCallId: 'x', content: [] })
    },
  },
  {
    name: 'wrapped tool result extension field',
    applies: row => row.type === 'tool/result' && object((message(row)?.['content'] as unknown[] | undefined)?.[0]) !== undefined,
    apply: (row) => { (object(((message(row) as Json)['content'] as unknown[])[0]) as Json)['note'] = 1 },
  },
  {
    name: 'deferred tool definition',
    applies: row => row.type === 'request/header' && object((object(object(row.data)?.['header'])?.['tools'] as unknown[] | undefined)?.[0]) !== undefined,
    apply: (row) => { (object((object(object(row.data)?.['header'])?.['tools'] as unknown[])[0]) as Json)['deferLoading'] = true },
  },
  {
    name: 'changed request system prompt',
    applies: row => row.type === 'request/header' && object(object(row.data)?.['header']) !== undefined,
    apply: (row) => { (object(object(row.data)?.['header']) as Json)['system'] = 'mutated prompt' },
  },
  {
    name: 'non-string request system prompt',
    applies: row => row.type === 'request/header' && object(object(row.data)?.['header']) !== undefined,
    apply: (row) => { (object(object(row.data)?.['header']) as Json)['system'] = 1 },
  },
  {
    name: 'empty request tools and adapter defaults',
    applies: row => row.type === 'request/header' && object(object(row.data)?.['header']) !== undefined,
    apply: (row) => {
      const header = object(object(row.data)?.['header']) as Json
      header['tools'] = []
      header['adapterDefaults'] = {}
    },
  },
  {
    name: 'code agent preset',
    applies: row => row.type === 'agent-preset/selected',
    apply: (row) => { (object(row.data) as Json)['agentPreset'] = 'code' },
  },
  {
    name: 'code-mode plugin source',
    applies: row => row.type === 'user/message' && object(message(row)?.['source']) !== undefined,
    apply: (row) => { (message(row) as Json)['source'] = { kind: 'plugin', plugin: 'tools-code-mode' } },
  },
  {
    name: 'unclassified message source',
    applies: row => MESSAGE_TYPES.has(row.type) && object(message(row)?.['source']) !== undefined,
    apply: (row) => { (object((message(row) as Json)['source']) as Json)['kind'] = 'vendor' },
  },
  {
    name: 'agent-message source without relay',
    applies: row => row.type === 'user/message' && object(message(row)?.['source']) !== undefined,
    apply: (row) => { (message(row) as Json)['source'] = { kind: 'agent-message', form: 'direct', senderSessionId: 'x' } },
  },
  {
    name: 'file content block',
    applies: row => row.type === 'user/message' && Array.isArray(message(row)?.['content']),
    apply: (row) => { ((message(row) as Json)['content'] as unknown[]).push({ type: 'file', attachment: { attachmentId: 'a', name: 'n', bytes: 1 } }) },
  },
  {
    name: 'file content block without name',
    applies: row => row.type === 'user/message' && Array.isArray(message(row)?.['content']),
    apply: (row) => { ((message(row) as Json)['content'] as unknown[]).push({ type: 'file', attachment: { attachmentId: 'a', bytes: 1 } }) },
  },
  {
    name: 'tool not started error',
    applies: row => row.type === 'tool/result' && object(row.data) !== undefined,
    apply: (row) => { (object(row.data) as Json)['error'] = { code: 'TOOL_NOT_STARTED', message: 'not started' } },
  },
  {
    name: 'feedback put event',
    applies: row => !MESSAGE_TYPES.has(row.type) && !row.type.startsWith('turn/') && !row.type.startsWith('step/'),
    apply: (row) => {
      row.type = 'feedback/message-put'
      row.data = { sessionId: 's', item: { messageId: 'm', rating: 'positive', version: '1', createdAt: 1, updatedAt: 1 } }
    },
  },
  {
    name: 'packed row short dt',
    applies: row => PACKED_TYPES.has(row.type) && Array.isArray(object(row.data)?.['dt']) && (object(row.data)?.['dt'] as unknown[]).length > 0,
    apply: (row) => { ((object(row.data) as Json)['dt'] as unknown[]).pop() },
  },
  {
    name: 'packed row negative gap',
    applies: row => PACKED_TYPES.has(row.type) && Array.isArray(object(row.data)?.['dt']) && (object(row.data)?.['dt'] as unknown[]).length > 0,
    apply: (row) => { ((object(row.data) as Json)['dt'] as unknown[])[0] = -5 },
  },
  {
    name: 'packed row other index',
    applies: row => PACKED_TYPES.has(row.type),
    apply: (row) => { (object(row.data) as Json)['index'] = 7 },
  },
  {
    name: 'packed row unexpected member',
    applies: row => PACKED_TYPES.has(row.type),
    apply: (row) => { row['seq'] = row['seq0'] },
  },
  {
    name: 'message without chunk citations',
    applies: row => row.type === 'assistant/message' && row['sourceEventSeqs'] !== undefined,
    apply: (row) => { delete row['sourceEventSeqs'] },
  },
  {
    name: 'message with empty chunk citations',
    applies: row => row.type === 'assistant/message' && row['sourceEventSeqs'] !== undefined,
    apply: (row) => { row['sourceEventSeqs'] = [] },
  },
  {
    name: 'legacy turn trigger',
    applies: row => row.type === 'turn/start',
    apply: (row) => { (row.data as Json)['trigger'] = { kind: 'user' } },
  },
  {
    name: 'legacy turn trigger with empty kind',
    applies: row => row.type === 'turn/start',
    apply: (row) => { (row.data as Json)['trigger'] = { kind: '' } },
  },
  {
    name: 'legacy disposed turn end',
    applies: row => row.type === 'turn/end',
    apply: (row) => { (row.data as Json)['reason'] = { kind: 'disposed' } },
  },
  {
    name: 'legacy aborted turn end',
    applies: row => row.type === 'turn/end',
    apply: (row) => { (row.data as Json)['reason'] = { kind: 'aborted' } },
  },
  {
    name: 'legacy error turn end',
    applies: row => row.type === 'turn/end',
    apply: (row) => { (row.data as Json)['reason'] = { kind: 'error', step: 1, message: 'failed' } },
  },
  {
    name: 'legacy error turn end with failure',
    applies: row => row.type === 'turn/end',
    apply: (row) => { (row.data as Json)['reason'] = { kind: 'error', step: 1, failure: { message: 'failed', code: 'SERVER', status: 500 } } },
  },
  {
    name: 'legacy error turn end with numeric code',
    applies: row => row.type === 'turn/end',
    apply: (row) => { (row.data as Json)['reason'] = { kind: 'error', step: 1, message: 'failed', code: 5 } },
  },
  {
    name: 'legacy request message prefix',
    applies: row => row.type === 'request/header',
    apply: (row) => { ((row.data as Json)['header'] as Json)['messagePrefix'] = [] },
  },
  {
    name: 'legacy request message prefix string',
    applies: row => row.type === 'request/header',
    apply: (row) => { ((row.data as Json)['header'] as Json)['messagePrefix'] = 'prefix' },
  },
  {
    name: 'fallback request header',
    applies: row => row.type === 'request/header',
    apply: (row) => { (row.data as Json)['reason'] = 'fallback' },
  },
  {
    name: 'legacy mode set',
    applies: row => row.type === 'permission/preset',
    apply: (row) => { row.type = 'mode/set'; row.data = { mode: 'plan' } },
  },
  {
    name: 'legacy steering message',
    applies: row => row.type === 'user/message' && object(object(row.data)?.['source'])?.['kind'] === 'user',
    apply: (row) => {
      const data = row.data as Json
      row.type = 'steering/message'
      row.data = { turn: 1, content: data['content'], source: data['source'] }
    },
  },
  {
    name: 'legacy wrapped steering message',
    applies: row => row.type === 'user/message' && object(object(row.data)?.['source'])?.['kind'] === 'user',
    apply: (row) => {
      row.type = 'steering/message'
      row.data = { turn: 1, message: row.data }
    },
  },
  {
    name: 'legacy retry without id',
    applies: row => row.type === 'llm/retry',
    apply: (row) => { delete (row.data as Json)['retryId'] },
  },
  {
    name: 'legacy assistant message',
    applies: row => row.type === 'assistant/message' && object(object(row.data)?.['message']) !== undefined,
    apply: (row) => {
      const data = row.data as Json
      const { content, source } = data['message'] as Json
      const { kind: _kind, ...legacySource } = source as Json
      delete data['message']
      data['content'] = content
      data[['pro', 'venance'].join('')] = legacySource
    },
  },
  {
    name: 'legacy tool result',
    applies: row => row.type === 'tool/result' && object(object(row.data)?.['message']) !== undefined,
    apply: (row) => {
      const data = row.data as Json
      const [block] = (data['message'] as Json)['content'] as Json[]
      delete data['message']
      Object.assign(data, { callId: block?.['toolCallId'], content: block?.['content'], isError: block?.['isError'] })
    },
  },
  {
    name: 'delivery marker for another Session',
    applies: row => row.type === 'session-log-deepseek/delivery-accepted',
    apply: (row) => { (row.data as Json)['sessionId'] = 'another-session' },
  },
  {
    name: 'unknown required type',
    applies: () => true,
    apply: (row) => { row.type = 'future/event' },
  },
  {
    name: 'unknown ignorable type',
    applies: () => true,
    apply: (row) => { row.type = 'future/event'; row['ignorable'] = true },
  },
]

const [scratchArg, binaryArg, limitArg = 'all', versionArg = '4'] = process.argv.slice(2)
if (scratchArg === undefined || binaryArg === undefined || !PARITY_VERSIONS.includes(versionArg)) {
  throw new Error('usage: parity-mutations.ts <scratch-dir> <dsh-session-open> [max-fixtures|all] [0|1|2|3|4]')
}
const version = Number(versionArg)
const scratch = resolve(scratchArg)
const repo = resolve(import.meta.dirname, '..', '..')
const fixtures = globSync(fixtureGlob(version), { cwd: repo }).sort().slice(0, limitArg === 'all' ? undefined : Number(limitArg))
await rm(scratch, { recursive: true, force: true })
const counts = new Map<string, { accepted: number; rejected: number }>()
const mismatches: string[] = []
let cases = 0
for (const [index, fixture] of fixtures.entries()) {
  const { id, lines } = materialize(await readFile(join(repo, fixture), 'utf8'), version)
  const [header, ...rows] = lines
  for (const mutation of MUTATIONS) {
    const targets = rows.flatMap((line, at) => mutation.applies(JSON.parse(line) as Row) ? [at] : [])
    for (const target of new Set([targets[0], targets.at(-1)])) {
      if (target === undefined) continue
      const row = JSON.parse(rows[target] as string) as Row
      mutation.apply(row)
      const line = JSON.stringify(row)
      const mutated = [header as string, ...rows.slice(0, target), mutation.rewrite?.(line) ?? line, ...rows.slice(target + 1)]
      const root = join(scratch, `${index}-${cases}`)
      cases += 1
      await writeArtifact(root, id, mutated, version)
      const ts = await typescriptOutcome(root, id)
      const rust = rustOutcome(binaryArg, root, id)
      await rm(root, { recursive: true, force: true })
      const tally = counts.get(mutation.name) ?? { accepted: 0, rejected: 0 }
      counts.set(mutation.name, tally)
      if (ts.ok !== rust.ok || (ts.ok && ts.value !== rust.value)) {
        mismatches.push(`${mutation.name} @ row ${target} of ${fixture}\n  typescript: ${ts.value.slice(0, 300)}\n  rust:       ${rust.value.slice(0, 300)}`)
      } else if (ts.ok) tally.accepted += 1
      else tally.rejected += 1
    }
  }
}
await rm(scratch, { recursive: true, force: true })
process.stdout.write(`${JSON.stringify({ fixtures: fixtures.length, cases, mismatches: mismatches.length, byMutation: Object.fromEntries(counts) })}\n`)
for (const mismatch of mismatches) process.stdout.write(`MISMATCH ${mismatch}\n`)
process.exitCode = mismatches.length === 0 ? 0 : 1
