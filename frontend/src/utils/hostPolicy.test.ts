// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import {
  buildsVmsByHand,
  DEFAULT_HOST_POLICY,
  hookCommandWarnings,
  hookRestrictions,
  hookScriptProblem,
  destinationsLabel,
  hooksLabel,
  isInStagingDir,
  isLockedDown,
  isWithin,
  runsAsLabel,
  sourceWarnings,
  sourcesLabel,
} from './hostPolicy'
import { policyReport } from '../test-utils/hostPolicyFixtures'

describe('isLockedDown', () => {
  it('is false for the defaults and for an agent that never reported', () => {
    expect(isLockedDown(policyReport())).toBe(false)
    expect(isLockedDown(null)).toBe(false)
  })

  it.each([
    { updates: 'off' as const },
    { hooks: 'local' as const },
    { restore: 'staging' as const },
    { database_dumps: false },
    { vms: false },
    { ssh_deploy: false },
    { destinations: [] },
    { sources: ['/etc'] },
    { destructive: 'approve' as const },
    { vm_domains: ['web01'] },
    { vm_staging_dir: '/srv/vm-staging' },
  ])('is true when the host narrows %o', (narrowed) => {
    expect(isLockedDown(policyReport({}, { ...DEFAULT_HOST_POLICY, ...narrowed }))).toBe(true)
  })
})

describe('labels', () => {
  it('names the hooks a host allows, with its scripts', () => {
    expect(hooksLabel('any', [])).toBe('Any command')
    expect(hooksLabel('off', [])).toBe('Off')
    expect(hooksLabel('local', ['flush.sh', 'dump'])).toBe(
      'Only scripts in /etc/assimilate/hooks.d: flush.sh, dump',
    )
    expect(hooksLabel('local', [])).toBe('Only scripts in /etc/assimilate/hooks.d (none there)')
  })

  it('names who the agent runs as', () => {
    expect(runsAsLabel(policyReport({ user: 'assimilate', runs_as_root: false }))).toBe(
      'assimilate',
    )
    expect(runsAsLabel(policyReport({ user: null, runs_as_root: true }))).toBe('root')
    expect(runsAsLabel(policyReport({ user: null, runs_as_root: false }))).toBe('not root')
  })
})

describe('hook restrictions', () => {
  it('sorts hosts into those refusing hooks and those running only their scripts', () => {
    const r = hookRestrictions([
      { host: 'a', report: policyReport({}, { hooks: 'off' }) },
      { host: 'b', report: policyReport({ hook_scripts: ['x.sh'] }, { hooks: 'local' }) },
      { host: 'c', report: null },
    ])
    expect(r.off).toEqual(['a'])
    expect(r.local).toEqual([{ host: 'b', scripts: ['x.sh'] }])
    expect(r.allOff).toBe(false)
  })

  it('is all off only when every host refuses hooks', () => {
    expect(
      hookRestrictions([{ host: 'a', report: policyReport({}, { hooks: 'off' }) }]).allOff,
    ).toBe(true)
    expect(hookRestrictions([]).allOff).toBe(false)
  })

  it('warns about a command that names no script on a host, without blocking blanks', () => {
    expect(hookScriptProblem('flush.sh', ['flush.sh'])).toBeNull()
    expect(hookScriptProblem('  ', ['flush.sh'])).toBeNull()
    expect(hookScriptProblem('systemctl stop app', ['flush.sh'])).toBe(
      '"systemctl stop app" is not a script in /etc/assimilate/hooks.d',
    )
    expect(
      hookCommandWarnings(['flush.sh', 'rm -rf /tmp/x'], [{ host: 'db', scripts: ['flush.sh'] }]),
    ).toEqual(['"rm -rf /tmp/x" is not a script in /etc/assimilate/hooks.d on db.'])
  })
})

describe('buildsVmsByHand', () => {
  it('is up to an admin where the agent is not root or restores are staged', () => {
    expect(buildsVmsByHand(null)).toBe(false)
    expect(buildsVmsByHand(policyReport({ runs_as_root: true }))).toBe(false)
    expect(buildsVmsByHand(policyReport({ runs_as_root: false }))).toBe(true)
    expect(buildsVmsByHand(policyReport({ runs_as_root: true }, { restore: 'staging' }))).toBe(true)
  })
})

describe('isInStagingDir', () => {
  it('accepts the staging directory and folders under it only', () => {
    expect(isInStagingDir('/var/lib/assimilate/restore')).toBe(true)
    expect(isInStagingDir('/var/lib/assimilate/restore/archive-1/')).toBe(true)
    expect(isInStagingDir('/var/lib/assimilate/restorex')).toBe(false)
    expect(isInStagingDir('/srv/restore')).toBe(false)
  })
})

describe('destinations and sources', () => {
  it('names where a host backs up to, and what', () => {
    expect(destinationsLabel(null)).toBe('Any')
    expect(destinationsLabel(undefined)).toBe('Any')
    expect(destinationsLabel([])).toBe('None')
    expect(sourcesLabel(null)).toBe('Any')
    expect(sourcesLabel([])).toBe('None')
    expect(sourcesLabel(['/etc', '/srv'])).toBe('/etc, /srv')
  })

  it('compares paths by whole components, as the agent does', () => {
    expect(isWithin('/srv/www', '/srv')).toBe(true)
    expect(isWithin('/srv', '/srv')).toBe(true)
    expect(isWithin('/srv/', '/srv')).toBe(true)
    expect(isWithin('/srv-other', '/srv')).toBe(false)
    expect(isWithin('/srv/../root', '/srv')).toBe(false)
    expect(isWithin('srv/www', '/srv')).toBe(false)
    expect(isWithin('/anything', '/')).toBe(true)
  })

  it('warns about a path a host that backs up only some folders refuses', () => {
    const targets = [
      { host: 'vps-mail', report: policyReport({}, { sources: ['/etc', '/var/mail'] }) },
      { host: 'web-01', report: policyReport() },
      { host: 'old', report: null },
      { host: 'locked', report: policyReport({}, { sources: [] }) },
    ]
    expect(sourceWarnings(['/etc/postfix', '', '/root'], targets)).toEqual([
      'vps-mail backs up only folders inside /etc, /var/mail, so it refuses backups of /root.',
      'locked backs up no folders, so it refuses backups of /etc/postfix.',
      'locked backs up no folders, so it refuses backups of /root.',
    ])
  })
})
