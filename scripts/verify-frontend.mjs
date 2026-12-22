#!/usr/bin/env node
// Validates the preserved upstream frontend artifacts embedded by the Rust server.
import { existsSync, readFileSync, statSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'

const root = resolve('frontend-dist')
const bootPath = join(root, 'boot.json')
if (!existsSync(bootPath)) throw new Error('frontend-dist/boot.json is missing')
const graph = JSON.parse(readFileSync(bootPath, 'utf8'))
if (typeof graph.rev !== 'string' || !Array.isArray(graph.entries) || !Array.isArray(graph.batches)) {
  throw new Error('boot manifest is malformed')
}
if (!graph.entries.length) throw new Error('boot manifest has no client entries')
if (!graph.release?.version) throw new Error('boot manifest release.version is missing')
const ids = new Set()
for (const entry of graph.entries) {
  if (ids.has(entry.id)) throw new Error(`duplicate boot entry ${entry.id}`)
  ids.add(entry.id)
  if (!/^@deepseek-ai\/[a-z0-9-]+$/.test(entry.id)) throw new Error(`unexpected package id ${entry.id}`)
  if (!entry.url.startsWith('plugins/??') || !entry.url.includes(`${entry.id}/client.js`)) {
    throw new Error(`entry ${entry.id} does not use an upstream combo URL`)
  }
  const file = join(root, 'plugins', entry.id, 'client.js')
  if (!existsSync(file) || statSync(file).size === 0) throw new Error(`missing client bundle for ${entry.id}`)
  if (!resolve(file).startsWith(root + sep)) throw new Error(`path escapes frontend root: ${file}`)
}
const batched = new Set()
let hasBootstrap = false
for (const batch of graph.batches) {
  if (!['bootstrap', 'application'].includes(batch.phase)) throw new Error(`bad batch phase ${batch.phase}`)
  if (batch.phase === 'bootstrap') hasBootstrap = true
  if (!Array.isArray(batch.entries) || batch.entries.length === 0) throw new Error('empty batch')
  for (const id of batch.entries) {
    if (!ids.has(id)) throw new Error(`batch names unknown entry ${id}`)
    if (batched.has(id)) throw new Error(`entry ${id} is in multiple batches`)
    batched.add(id)
  }
}
if (!hasBootstrap) throw new Error('no bootstrap batch')
for (const id of ids) if (!batched.has(id)) throw new Error(`entry ${id} is in no batch`)
const shellIndex = join(root, 'shell', 'index.html')
if (!existsSync(shellIndex) || !readFileSync(shellIndex, 'utf8').includes('id="root"')) {
  throw new Error('preserved shell index.html is missing #root')
}
console.log(`frontend artifacts ok: ${graph.entries.length} entries, ${graph.batches.length} batches, release ${graph.release.version}`)
