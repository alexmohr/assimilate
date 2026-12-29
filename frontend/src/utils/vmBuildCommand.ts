// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { VmBuildAction, VmBuildRequest } from '../types/generated'

const ACTION_FLAGS: Record<VmBuildAction, string> = {
  files_only: ' --files-only',
  define: '',
  define_and_start: ' --start',
}

/** `text` as one word of a shell command. */
function shellQuote(text: string): string {
  return /^[A-Za-z0-9/._-]+$/.test(text) ? text : `'${text.replaceAll("'", "'\\''")}'`
}

/** The command that builds a restored virtual machine on a host whose agent is not root. */
export function vmBuildCommand(build: VmBuildRequest): string {
  const source = shellQuote(build.source_dir)
  const name = shellQuote(build.name)
  const images = shellQuote(build.image_dir)
  return (
    `sudo assimilate-agent build-vm --source ${source} --name ${name}` +
    ` --image-dir ${images}${ACTION_FLAGS[build.action]}`
  )
}
