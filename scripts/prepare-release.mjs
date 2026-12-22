#!/usr/bin/env node
// Merge per-platform artifact downloads into one release directory and SHA256SUMS.txt.
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const inputRoot = resolve('release-assets')
const outDir = resolve('dist-release')
rmSync(outDir, { recursive: true, force: true })
mkdirSync(outDir, { recursive: true })
const rows = []
function walk(dir) {
  if (!existsSync(dir)) return
  for (const name of readdirSync(dir)) {
    const full = join(dir, name)
    const st = statSync(full)
    if (st.isDirectory()) walk(full)
    else if (name !== 'checksums.txt') {
      const dest = join(outDir, name)
      copyFileSync(full, dest)
      const hash = createHash('sha256').update(readFileSync(dest)).digest('hex')
      rows.push(`${hash}  ${name}`)
    }
  }
}
walk(inputRoot)
if (!rows.length) {
  console.error('no downloaded release artifacts found')
  process.exit(1)
}
rows.sort()
writeFileSync(join(outDir, 'SHA256SUMS.txt'), rows.join('\n') + '\n')
console.log(`prepared ${rows.length} release files in ${outDir}`)
