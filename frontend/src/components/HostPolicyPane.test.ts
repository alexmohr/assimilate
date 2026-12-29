// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import HostPolicyPane from './HostPolicyPane.vue'
import { infoGridRows } from '../test-utils/dependencyFixtures'
import { policyReport } from '../test-utils/hostPolicyFixtures'
import type { HostPolicyReport } from '../types/generated'

function render(report: HostPolicyReport | null): ReturnType<typeof mount> {
  return mount(HostPolicyPane, { props: { report } })
}

describe('HostPolicyPane', () => {
  it('spells out a locked-down host, read from its policy file', () => {
    const wrapper = render(
      policyReport(
        {
          hook_scripts: ['pre-mail-flush.sh'],
          runs_as_root: false,
          user: 'assimilate',
          self_update: 'disabled_by_host',
          release_key: 'RWQ3f9a2',
        },
        {
          updates: 'off',
          hooks: 'local',
          restore: 'staging',
          database_dumps: false,
          vms: false,
          ssh_deploy: false,
          destinations: [
            {
              host: 'nas.lan',
              port: 2222,
              user: 'borg',
              path: '/srv/borg',
              host_key: 'ssh-ed25519 AAAA',
            },
            { host: 'backup.example', port: null, user: null, path: null, host_key: null },
          ],
          sources: ['/etc', '/srv'],
          destructive: 'approve',
        },
      ),
    )

    expect(wrapper.text()).toContain('Set on the host in /etc/assimilate/policy.toml')
    expect(wrapper.text()).toContain('Upgrades never change it.')
    expect(infoGridRows(wrapper)).toEqual({
      'Agent updates': 'Off',
      'Self-update': 'Off on this host',
      'Release key': 'RWQ3f9a2',
      'Runs as': 'assimilate',
      Hooks: 'Only scripts in /etc/assimilate/hooks.d: pre-mail-flush.sh',
      Restores: 'Staging only, to /var/lib/assimilate/restore/',
      'Database dumps': 'Off',
      'Virtual machines': 'Off',
      'Deploy over SSH': 'Off',
      'Backs up to':
        'borg @ nas.lan : 2222 · /srv/borg · host key pinned; any user @ backup.example : any port · any path',
      'Backs up folders': '/etc, /srv',
      'Deleting archives': 'Only once an admin on the host approves each deletion',
    })
  })

  it('says the defaults apply on a host without a policy file', () => {
    const wrapper = render(policyReport({ source: 'default', self_update: 'no_updater' }))
    expect(wrapper.text()).toContain('This host has no policy file, so the defaults apply')
    expect(infoGridRows(wrapper)).toMatchObject({
      'Agent updates': 'Signed',
      'Self-update': 'No updater · one upgrade over SSH installs it',
      Hooks: 'Any command',
      Restores: 'Anywhere',
      'Deploy over SSH': 'On',
      'Backs up to': 'Any',
      'Backs up folders': 'Any',
      'Deleting archives': 'Allowed',
    })
  })

  it('says Windows has no policy file', () => {
    const wrapper = render(
      policyReport({ source: 'unsupported', self_update: 'unsupported', release_key: null }),
    )
    expect(wrapper.text()).toContain('Windows has no policy file')
    expect(infoGridRows(wrapper)).toMatchObject({
      'Self-update': 'Not supported on this platform',
      'Release key': 'None',
    })
  })

  it('says a host with empty lists backs up nowhere and nothing', () => {
    const wrapper = render(policyReport({}, { destinations: [], sources: [], destructive: 'off' }))
    expect(infoGridRows(wrapper)).toMatchObject({
      'Backs up to': 'None',
      'Backs up folders': 'None',
      'Deleting archives': 'Off',
    })
  })

  it('says who snapshots the virtual machines, and which of them', () => {
    const wrapper = render(
      policyReport(
        { runs_as_root: false, user: 'assimilate', vm_helper: 'ready' },
        { vm_domains: ['web01', 'build01'], vm_staging_dir: '/srv/vm-staging' },
      ),
    )
    expect(infoGridRows(wrapper)).toMatchObject({
      'Virtual machines': 'On',
      'VM snapshots': 'By the helper on the host, which runs as root',
      'Allowed VMs': 'web01, build01',
      'VM staging folder': '/srv/vm-staging',
    })
  })

  it.each([
    ['not_needed', 'By the agent itself, as root'],
    ['missing', 'Not possible · the agent is not root and the host has no helper'],
    [null, 'Not reported'],
  ] as const)('explains the virtual machine helper being %s', (vm_helper, label) => {
    const wrapper = render(policyReport({ vm_helper }))
    expect(infoGridRows(wrapper)).toMatchObject({
      'VM snapshots': label,
      'Allowed VMs': 'Any',
      'VM staging folder': 'Any',
    })
  })

  it('explains an agent that never reported a policy', () => {
    const wrapper = render(null)
    expect(wrapper.text()).toContain("This agent hasn't reported a host policy")
    expect(wrapper.find('.info-grid').exists()).toBe(false)
  })
})
