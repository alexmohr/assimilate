// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { vmBuildCommand } from './vmBuildCommand'
import type { VmBuildRequest } from '../types/generated'

const BUILD: VmBuildRequest = {
  source_dir: '/var/lib/assimilate/restore/srv/vm-staging/web01',
  name: 'web01-restored',
  image_dir: '/var/lib/libvirt/images',
  action: 'define',
}

describe('vmBuildCommand', () => {
  it('names the files, the machine and the image folder', () => {
    expect(vmBuildCommand(BUILD)).toBe(
      'sudo assimilate-agent build-vm --source /var/lib/assimilate/restore/srv/vm-staging/web01' +
        ' --name web01-restored --image-dir /var/lib/libvirt/images',
    )
  })

  it.each([
    ['files_only', ' --files-only'],
    ['define_and_start', ' --start'],
  ] as const)('says what to do with the images for %s', (action, flag) => {
    expect(vmBuildCommand({ ...BUILD, action }).endsWith(flag)).toBe(true)
  })

  it('keeps anything a shell would read as one plain word', () => {
    const command = vmBuildCommand({ ...BUILD, name: "x'; id #", image_dir: '/srv/$(id) a' })
    expect(command).toContain(String.raw`--name 'x'\''; id #' --image-dir '/srv/$(id) a'`)
  })
})
