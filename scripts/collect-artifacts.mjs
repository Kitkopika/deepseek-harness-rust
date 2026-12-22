#!/usr/bin/env node
// Collect Tauri bundles and the native CLI into artifacts/ with SHA-256 checksums.
import { createHash } from 'node:crypto'
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { basename, extname, join, resolve } from 'node:path'

const platform = process.argv[2] || 'unknown'
const targetRoot = resolve('target/release')
const outDir = resolve('artifacts')
rmSync(outDir, { recursive: true, force: true })
mkdirSync(outDir, { recursive: true })

const wanted = new Set(['.exe', '.msi', '.appimage', '.deb', '.dmg'])
const buildTools = /^(linuxdeploy|appimagetool)/i
const collected = []
function walk(dir) {
  if (!existsSync(dir)) return
  for (const name of readdirSync(dir)) {
    const full = join(dir, name)
    const st = statSync(full)
    if (st.isDirectory()) walk(full)
    else if (wanted.has(extname(name).toLowerCase()) && st.size > 0 && !buildTools.test(name)) collected.push(full)
  }
}
walk(join(targetRoot, 'bundle'))
const cliName = process.platform === 'win32' ? 'dsh-rs.exe' : 'dsh-rs'
const cli = join(targetRoot, cliName)
if (existsSync(cli)) collected.push(cli)
if (!collected.length) {
  console.error(`no artifacts found for ${platform} under ${targetRoot}`)
  process.exit(1)
}

const rows = []
for (const source of collected) {
  let name = basename(source).replace(/\s+/g, '-')
  if (name.startsWith('dsh-rs')) name = `${platform}-${name}`
  const dest = join(outDir, name)
  cpSync(source, dest)
  const hash = createHash('sha256').update(readFileSync(dest)).digest('hex')
  rows.push(`${hash}  ${name}`)
  console.log(`${hash}  ${name} (${statSync(dest).size} bytes)`)
}
rows.sort()
writeFileSync(join(outDir, 'checksums.txt'), rows.join('\n') + '\n')
