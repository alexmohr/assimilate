// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect } from 'vitest'
import { renderWithPlugins } from '../test-utils'
import SshKeyRotationNotice from './SshKeyRotationNotice.vue'
import type { SshKeyRegeneratedResponse } from '../types/generated'

function result(overrides: Partial<SshKeyRegeneratedResponse> = {}): SshKeyRegeneratedResponse {
  return {
    public_key: 'ssh-ed25519 AAAA-new assimilate-server',
    admin_public_key: 'ssh-ed25519 BBBB assimilate-admin',
    ssh_agent: { status: 'reloaded' },
    append_only_repos: [],
    ...overrides,
  }
}

describe('SshKeyRotationNotice', () => {
  it('shows nothing once the agent holds the new key and no repository is append-only', () => {
    const wrapper = renderWithPlugins(SshKeyRotationNotice, { props: { result: result() } })

    expect(wrapper.text()).toBe('')
  })

  it('warns that the agent kept the old key, with the reason', () => {
    const wrapper = renderWithPlugins(SshKeyRotationNotice, {
      props: {
        result: result({
          ssh_agent: { status: 'failed', message: 'could not reach the SSH agent: refused' },
        }),
      },
    })

    const warning = wrapper.find('[data-testid="ssh-agent-reload-failed"]')
    expect(warning.attributes('role')).toBe('alert')
    expect(warning.text()).toContain('still offers the old key')
    expect(warning.text()).toContain('could not reach the SSH agent: refused')
    expect(warning.text()).toContain('until the server restarts')
  })

  it('says when the server has no SSH agent', () => {
    const wrapper = renderWithPlugins(SshKeyRotationNotice, {
      props: { result: result({ ssh_agent: { status: 'no_agent' } }) },
    })

    expect(wrapper.find('[data-testid="ssh-agent-none"]').text()).toContain('without an SSH agent')
    expect(wrapper.find('[data-testid="ssh-agent-reload-failed"]').exists()).toBe(false)
  })

  it('links every append-only repository to its Append-only settings', () => {
    const wrapper = renderWithPlugins(SshKeyRotationNotice, {
      props: {
        result: result({
          append_only_repos: [
            { id: 4, name: 'offsite' },
            { id: 9, name: 'vault' },
          ],
        }),
      },
    })

    const note = wrapper.find('[data-testid="ssh-key-append-only-repos"]')
    expect(note.text()).toContain('2 append-only repositories')
    expect(note.text()).toContain('Reapply')
    const links = note.findAll('.override-link')
    expect(links.map((l) => l.text())).toEqual(['offsite', 'vault'])
  })

  it('names a single append-only repository in the singular', () => {
    const wrapper = renderWithPlugins(SshKeyRotationNotice, {
      props: { result: result({ append_only_repos: [{ id: 4, name: 'offsite' }] }) },
    })

    expect(wrapper.text()).toContain('1 append-only repository:')
  })
})
