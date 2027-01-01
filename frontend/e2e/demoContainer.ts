// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { execFileSync, execSync } from 'node:child_process'

/** Find the running demo server container by its compose service label. */
export function demoContainer(): string {
  const out = execSync(
    "docker ps --filter 'label=com.docker.compose.service=demo' --format '{{.Names}}'",
    { timeout: 10_000 },
  )
    .toString()
    .trim()
  const name = out.split('\n').find((n) => n.trim())
  if (!name) throw new Error('demo container not found — is the demo environment running?')
  return name.trim()
}

/** Runs `sql` on the demo's database, from the demo server container. */
export function demoSql(sql: string): void {
  const env = ['-e', 'PGPASSWORD=borg_demo']
  const psql = ['psql', '-h', 'postgres', '-U', 'borg', '-d', 'borg', '-v', 'ON_ERROR_STOP=1']
  execFileSync('docker', ['exec', ...env, demoContainer(), ...psql, '-c', sql], {
    timeout: 10_000,
  })
}

/** Runs the shell command `line` as `user` in the demo server container. */
export function demoShell(user: string, line: string): void {
  execFileSync('docker', ['exec', demoContainer(), 'su', '-c', line, user], { timeout: 60_000 })
}
