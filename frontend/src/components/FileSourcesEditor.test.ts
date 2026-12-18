// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import FileSourcesEditor from './FileSourcesEditor.vue'
import { policyReport } from '../test-utils/hostPolicyFixtures'
import type { HookCommand } from '../types/generated'
import type { HostHookTarget } from '../utils/hostPolicy'

function mountEditor(
  hookTargets: HostHookTarget[],
  preCommands: HookCommand[] = [],
  postCommands: HookCommand[] = [],
): VueWrapper {
  return mount(FileSourcesEditor, {
    props: {
      idPrefix: 'test',
      paths: '',
      excludes: '',
      includes: '',
      fileChangePatterns: '',
      preCommands,
      postCommands,
      hookTargets,
    },
  })
}

function addButtons(wrapper: VueWrapper): HTMLButtonElement[] {
  return wrapper
    .findAll('button')
    .filter((b) => b.text() === '+ Add command')
    .map((b) => b.element as HTMLButtonElement)
}

describe('FileSourcesEditor and the host policy', () => {
  it('says nothing for hosts that run any command', () => {
    const wrapper = mountEditor([{ host: 'web-01', report: policyReport() }])
    expect(wrapper.find('[data-testid="hooks-off-notice"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="hooks-local-notice"]').exists()).toBe(false)
    expect(addButtons(wrapper).every((b) => !b.disabled)).toBe(true)
  })

  it('refuses new commands when every host turns hooks off', () => {
    const wrapper = mountEditor([{ host: 'vault-01', report: policyReport({}, { hooks: 'off' }) }])
    expect(wrapper.get('[data-testid="hooks-off-notice"]').text()).toContain(
      'vault-01 refuses hook commands',
    )
    expect(wrapper.get('[data-testid="hooks-off-notice"]').text()).toContain(
      'makes its backups fail',
    )
    expect(addButtons(wrapper)).toHaveLength(2)
    expect(addButtons(wrapper).every((b) => b.disabled)).toBe(true)
  })

  it('still takes commands when only some hosts turn hooks off', () => {
    const wrapper = mountEditor([
      { host: 'vault-01', report: policyReport({}, { hooks: 'off' }) },
      { host: 'web-01', report: null },
    ])
    expect(wrapper.find('[data-testid="hooks-off-notice"]').exists()).toBe(true)
    expect(addButtons(wrapper).every((b) => !b.disabled)).toBe(true)
  })

  it("lists a host's own scripts and warns about a command that is none of them", () => {
    const wrapper = mountEditor(
      [
        {
          host: 'mail-01',
          report: policyReport({ hook_scripts: ['pre-mail-flush.sh'] }, { hooks: 'local' }),
        },
      ],
      [
        { command: 'pre-mail-flush.sh', timeout_seconds: null },
        { command: 'systemctl stop postfix', timeout_seconds: null },
      ],
    )
    const notice = wrapper.get('[data-testid="hooks-local-notice"]').text()
    expect(notice).toContain('mail-01 runs only scripts in /etc/assimilate/hooks.d')
    expect(notice).toContain('pre-mail-flush.sh')
    expect(notice).toContain("Enter a script's name as the command.")

    const warnings = wrapper.findAll('.state-warning').map((w) => w.text())
    expect(warnings).toEqual([
      '"systemctl stop postfix" is not a script in /etc/assimilate/hooks.d on mail-01.',
    ])
  })

  it("warns about a post-backup command that is not one of the host's scripts", () => {
    const wrapper = mountEditor(
      [{ host: 'mail-01', report: policyReport({ hook_scripts: [] }, { hooks: 'local' }) }],
      [],
      [{ command: 'systemctl start postfix', timeout_seconds: null }],
    )
    const warnings = wrapper.findAll('.file-sources-cmds .state-warning').map((w) => w.text())
    expect(warnings).toEqual([
      '"systemctl start postfix" is not a script in /etc/assimilate/hooks.d on mail-01.',
    ])
  })

  it('warns about a backup path outside the folders a host backs up', () => {
    const wrapper = mount(FileSourcesEditor, {
      props: {
        idPrefix: 'test',
        paths: '/etc\n/root\n',
        excludes: '',
        includes: '',
        fileChangePatterns: '',
        preCommands: [],
        postCommands: [],
        hookTargets: [{ host: 'vps-mail', report: policyReport({}, { sources: ['/etc'] }) }],
      },
    })
    expect(wrapper.findAll('[data-testid="source-outside-policy"]').map((w) => w.text())).toEqual([
      'vps-mail backs up only folders inside /etc, so it refuses backups of /root.',
    ])
  })
})
