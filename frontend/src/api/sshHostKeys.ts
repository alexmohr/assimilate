// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { SshHostKeyScan } from '../types/generated/SshHostKeyScan'

/** Connects to a host without logging in and returns the key it presents. */
export async function scanSshHostKey(sshHost: string, sshPort: number): Promise<SshHostKeyScan> {
  const response = await apiClient.post<SshHostKeyScan>('/ssh/host-keys/scan', {
    ssh_host: sshHost,
    ssh_port: sshPort,
  })
  return response.data
}

/** Pins the key a scan found, so the server logs in to the host while it presents it. */
export async function pinSshHostKey(scan: SshHostKeyScan): Promise<SshHostKeyScan> {
  const response = await apiClient.post<SshHostKeyScan>('/ssh/host-keys', {
    ssh_host: scan.ssh_host,
    ssh_port: scan.ssh_port,
    host_key: scan.host_key,
  })
  return response.data
}
