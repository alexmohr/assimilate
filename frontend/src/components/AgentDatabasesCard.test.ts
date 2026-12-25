// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { clickSectionButton, renderWithPlugins, startEditingSection } from '../test-utils'
import { apiClient } from '../api/client'
import AgentDatabasesCard from './AgentDatabasesCard.vue'
import { NO_RUNTIMES } from '../utils/databaseRuntimes'
import BaseSegmented from './BaseSegmented.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { AgentRow } from '../types/agent'
import type { ScheduleRow } from '../types/schedule'
import type {
  AgentDatabaseSourceResponse,
  AgentDatabasesResponse,
  DatabaseRuntimes,
} from '../types/generated'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), put: vi.fn(), post: vi.fn() },
}))

const AGENT = { hostname: 'k3s-node-01', domain: null } as unknown as AgentRow

const CLUSTER: DatabaseRuntimes = {
  ...NO_RUNTIMES,
  kubernetes: true,
  kubeconfig_path: '/etc/assimilate/kubeconfig',
}

function source(overrides: Partial<AgentDatabaseSourceResponse> = {}): AgentDatabaseSourceResponse {
  return {
    runtime: 'kubernetes',
    namespace: 'shop',
    name: 'orders-db',
    included: true,
    kind: 'cnpg_cluster',
    engine: 'postgresql',
    pod: 'orders-db-2',
    container: 'postgres',
    databases: ['orders', 'payments'],
    last_error: null,
    last_scanned_at: '2026-10-14T02:00:00Z',
    ...overrides,
  }
}

function response(
  sources: AgentDatabaseSourceResponse[] = [source()],
  overrides: Partial<AgentDatabasesResponse['settings']> = {},
): AgentDatabasesResponse {
  return {
    settings: {
      dump_dir: '/var/lib/assimilate/database-dumps',
      runtimes: CLUSTER,
      selection: 'all',
      ...overrides,
    },
    sources,
  }
}

async function mount(props: Record<string, unknown> = {}) {
  const wrapper = renderWithPlugins(AgentDatabasesCard, {
    props: { agent: AGENT, canEdit: true, ...props },
  })
  await flushPromises()
  return wrapper
}

describe('AgentDatabasesCard', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset()
    vi.mocked(apiClient.put).mockReset()
    vi.mocked(apiClient.post).mockReset()
    vi.mocked(apiClient.get).mockResolvedValue({ data: response() } as never)
    vi.mocked(apiClient.put).mockResolvedValue({ data: response() } as never)
    vi.mocked(apiClient.post).mockResolvedValue({ data: response() } as never)
  })

  it('summarizes the host settings and lists each source with its databases', async () => {
    const text = (await mount()).text()
    expect(text).toContain('/etc/assimilate/kubeconfig')
    expect(text).toContain('/var/lib/assimilate/database-dumps')
    expect(text).toContain('shop/orders-db')
    expect(text).toContain('orders-db-2 (postgres)')
    expect(text).toContain('CloudNativePG')
    expect(text).toContain('orders, payments')
    expect(apiClient.get).toHaveBeenCalledWith('/agents/k3s-node-01/databases', expect.anything())
  })

  it('says when no kubeconfig is set and when a source was never scanned', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response(
        [
          source({
            kind: null,
            engine: null,
            pod: null,
            container: null,
            databases: [],
            last_scanned_at: null,
            last_error: 'not found in the last scan',
          }),
        ],
        { runtimes: { ...CLUSTER, kubeconfig_path: null }, selection: 'selected' },
      ),
    } as never)
    const text = (await mount()).text()
    expect(text).toContain('Searched with the agent default kubeconfig')
    expect(text).toContain('Only the sources selected below')
    expect(text).toContain('Not scanned')
    expect(text).toContain('None found')
    expect(text).toContain('Never')
    expect(text).toContain('not found in the last scan')
    expect(text).toContain('Turn a source on to dump its databases')
  })

  it('shows an empty state before the first scan', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: response([]) } as never)
    expect((await mount()).text()).toContain('No database sources found')
  })

  it('reports a failed load', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('boom'))
    expect((await mount()).text()).toContain('boom')
  })

  it('saves the settings, sending an empty kubeconfig as null', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    await wrapper.find('#db-kubeconfig').setValue('   ')
    await wrapper.find('#db-dump-dir').setValue(' /srv/dumps ')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/database-backup',
      {
        selection: 'all',
        dump_dir: '/srv/dumps',
        runtimes: { ...CLUSTER, kubeconfig_path: null },
      },
      expect.anything(),
    )
  })

  it('asks how to reach containers and the host server once they are turned on', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    expect(wrapper.find('#db-docker-socket').exists()).toBe(false)
    expect(wrapper.find('#db-host-user').exists()).toBe(false)

    const toggle = (label: string): void => {
      const found = wrapper.findAllComponents(ToggleSwitch).find((t) => t.props('label') === label)
      found?.vm.$emit('update:modelValue', true)
    }
    toggle('Search Docker or Podman containers')
    toggle('Dump PostgreSQL on this host')
    await flushPromises()
    await wrapper.find('#db-docker-socket').setValue('/run/podman/podman.sock')
    await wrapper.find('#db-host-user').setValue('pgadmin')
    await wrapper.find('#db-host-socket').setValue('/var/run/postgresql')
    await wrapper.find('#db-host-port').setValue('5433')
    await wrapper.find('#db-host-bin').setValue('/usr/lib/postgresql/16/bin')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/database-backup',
      expect.objectContaining({
        runtimes: {
          ...CLUSTER,
          docker: true,
          docker_socket: '/run/podman/podman.sock',
          host: true,
          host_os_user: 'pgadmin',
          host_socket_dir: '/var/run/postgresql',
          host_port: 5433,
          host_bin_dir: '/usr/lib/postgresql/16/bin',
        },
      }),
      expect.anything(),
    )
  })

  it('asks how to reach MySQL, MariaDB and MongoDB on the host once they are turned on', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    expect(wrapper.find('#db-host-mysql-socket').exists()).toBe(false)
    expect(wrapper.find('#db-host-mongodb-config').exists()).toBe(false)

    const toggle = (label: string): void => {
      const found = wrapper.findAllComponents(ToggleSwitch).find((t) => t.props('label') === label)
      found?.vm.$emit('update:modelValue', true)
    }
    toggle('Dump MySQL or MariaDB on this host')
    toggle('Dump MongoDB on this host')
    await flushPromises()
    wrapper
      .findAllComponents(BaseSegmented)
      .find((s) => s.props('label') === 'Which server is installed')
      ?.vm.$emit('update:modelValue', 'mariadb')
    await wrapper.find('#db-host-mysql-user').setValue('mysql')
    await wrapper.find('#db-host-mysql-socket').setValue('/run/mysqld/mysqld.sock')
    await wrapper.find('#db-host-mysql-port').setValue('3307')
    await wrapper.find('#db-host-mysql-bin').setValue('/opt/mariadb/bin')
    await wrapper.find('#db-host-mongodb-user').setValue('mongodb')
    await wrapper.find('#db-host-mongodb-config').setValue('/etc/assimilate/mongodump.yaml')
    await wrapper.find('#db-host-mongodb-bin').setValue('/opt/mongodb/bin')
    await wrapper.find('#db-host-mongodb-port').setValue('banana')

    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('Give the MariaDB server a socket or a port, not both.')

    await wrapper.find('#db-host-mysql-socket').setValue('')
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('The MongoDB port must be a whole number')

    await wrapper.find('#db-host-mongodb-port').setValue('')
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/database-backup',
      expect.objectContaining({
        runtimes: {
          ...CLUSTER,
          host_mysql: {
            ...CLUSTER.host_mysql,
            enabled: true,
            engine: 'mariadb',
            os_user: 'mysql',
            port: 3307,
            bin_dir: '/opt/mariadb/bin',
          },
          host_mongodb: {
            ...CLUSTER.host_mongodb,
            enabled: true,
            os_user: 'mongodb',
            config_file: '/etc/assimilate/mongodump.yaml',
            bin_dir: '/opt/mongodb/bin',
          },
        },
      }),
      expect.anything(),
    )
  })

  it('asks which SQLite files on the host to dump once they are turned on', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    expect(wrapper.find('#db-host-sqlite-files').exists()).toBe(false)

    wrapper
      .findAllComponents(ToggleSwitch)
      .find((t) => t.props('label') === 'Dump SQLite files on this host')
      ?.vm.$emit('update:modelValue', true)
    await flushPromises()
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('Name at least one SQLite database file to dump.')

    await wrapper.find('#db-host-sqlite-files').setValue('/srv/app/app.db\n\n /srv/wiki/wiki.db ')
    await wrapper.find('#db-host-sqlite-user').setValue('app')
    await wrapper.find('#db-host-sqlite-bin').setValue('/opt/sqlite/bin')
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/database-backup',
      expect.objectContaining({
        runtimes: {
          ...CLUSTER,
          host_sqlite: {
            enabled: true,
            os_user: 'app',
            files: ['/srv/app/app.db', '/srv/wiki/wiki.db'],
            bin_dir: '/opt/sqlite/bin',
          },
        },
      }),
      expect.anything(),
    )
  })

  it('folds each place to a line that says how it is reached', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    expect(wrapper.findAll('.edit-block .flush-caption').map((c) => c.text())).toEqual([
      'Search in',
      'Installed on this host',
      'Storage',
    ])
    const row = (title: string) =>
      wrapper.findAll('.disclosure-row').find((r) => r.find('.disclosure-title').text() === title)!
    // What is on starts open; the rest says it is off.
    expect(row('Kubernetes cluster').find('.disclosure-preview').exists()).toBe(false)
    expect(row('MongoDB').find('.disclosure-preview').text()).toBe('Off')

    await row('Kubernetes cluster').find('.disclosure-head').trigger('click')
    expect(wrapper.find('#db-kubeconfig').exists()).toBe(false)
    expect(row('Kubernetes cluster').find('.disclosure-preview').text()).toBe(
      '/etc/assimilate/kubeconfig',
    )
  })

  it('stops searching the cluster once its switch is turned off', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    expect(wrapper.find('#db-kubeconfig').exists()).toBe(true)

    wrapper
      .findAllComponents(ToggleSwitch)
      .find((t) => t.props('label') === 'Search the Kubernetes cluster')
      ?.vm.$emit('update:modelValue', false)
    await flushPromises()
    expect(wrapper.find('#db-kubeconfig').exists()).toBe(false)
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/database-backup',
      expect.objectContaining({
        runtimes: expect.objectContaining({ kubernetes: false }),
      }),
      expect.anything(),
    )
  })

  it('names container and host sources the way their runtime does', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response(
        [
          source({
            runtime: 'docker',
            namespace: '',
            name: 'wiki-db',
            kind: 'container',
            pod: 'wiki-db',
            container: '',
          }),
          source({
            runtime: 'host',
            namespace: '',
            name: 'postgresql',
            kind: 'host',
            pod: '',
            container: 'postgres',
          }),
        ],
        { runtimes: { ...CLUSTER, docker: true, host: true } },
      ),
    } as never)
    const text = (await mount()).text()
    expect(text).toContain('container wiki-db')
    expect(text).toContain('Labelled container')
    expect(text).toContain('PostgreSQL on this host')
    expect(text).toContain('as postgres')
    expect(text).toContain('Host server')
    expect(text).toContain('Dumped as postgres')
  })

  it('says which engine each source runs', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response(
        [
          source({}),
          source({
            runtime: 'docker',
            namespace: 'wiki',
            name: 'db',
            kind: 'container',
            engine: 'mariadb',
            pod: 'wiki-db-1',
            container: '',
          }),
          source({ name: 'chat', kind: 'annotated', engine: 'mongodb' }),
          source({ name: 'fresh', kind: null, engine: null }),
        ],
        { runtimes: { ...CLUSTER, docker: true } },
      ),
    } as never)
    const rows = (await mount()).findAll('tbody tr').map((row) => row.text())
    expect(rows[0]).toContain('PostgreSQL')
    expect(rows[1]).toContain('MariaDB')
    expect(rows[2]).toContain('MongoDB')
    expect(rows[3]).toContain('Not scanned')
    expect(rows[3]).not.toMatch(/PostgreSQL|MariaDB|MongoDB|MySQL/)
  })

  it('keeps the form open and says why when saving fails', async () => {
    vi.mocked(apiClient.put).mockRejectedValue(new Error('the dump directory must not be below'))
    const wrapper = await mount()
    await startEditingSection(wrapper)
    await clickSectionButton(wrapper, 'Save')
    expect(wrapper.text()).toContain('the dump directory must not be below')
    expect(wrapper.find('#db-dump-dir').exists()).toBe(true)
  })

  it('refuses a port that is not a number instead of sending the default', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    wrapper
      .findAllComponents(ToggleSwitch)
      .find((t) => t.props('label') === 'Dump PostgreSQL on this host')
      ?.vm.$emit('update:modelValue', true)
    await flushPromises()
    await wrapper.find('#db-host-port').setValue('abc')

    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('whole number from 1 to 65535')

    vi.mocked(apiClient.post).mockClear()
    await clickSectionButton(wrapper, 'Scan for databases')
    expect(apiClient.post).not.toHaveBeenCalled()
  })

  it('ignores the port of a host search that was turned off again', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    const hostToggle = () =>
      wrapper
        .findAllComponents(ToggleSwitch)
        .find((t) => t.props('label') === 'Dump PostgreSQL on this host')
    hostToggle()?.vm.$emit('update:modelValue', true)
    await flushPromises()
    await wrapper.find('#db-host-port').setValue('abc')
    hostToggle()?.vm.$emit('update:modelValue', false)
    await flushPromises()

    await clickSectionButton(wrapper, 'Scan for databases')
    expect(apiClient.post).toHaveBeenCalled()
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).toHaveBeenCalled()
    expect(wrapper.text()).not.toContain('whole number from 1 to 65535')
  })

  it('throws away an abandoned edit', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    await wrapper.find('#db-dump-dir').setValue('/elsewhere')
    await clickSectionButton(wrapper, 'Cancel')
    expect(wrapper.text()).toContain('/var/lib/assimilate/database-dumps')
    expect(wrapper.text()).not.toContain('/elsewhere')
  })

  it('scans with the saved settings, or the ones in the open form', async () => {
    const wrapper = await mount()
    await clickSectionButton(wrapper, 'Scan for databases')
    expect(apiClient.post).toHaveBeenLastCalledWith(
      '/agents/k3s-node-01/databases/scan',
      { runtimes: null },
      expect.anything(),
    )

    await startEditingSection(wrapper)
    await wrapper.find('#db-kubeconfig').setValue('/tmp/try-this')
    await clickSectionButton(wrapper, 'Scan for databases')
    expect(apiClient.post).toHaveBeenLastCalledWith(
      '/agents/k3s-node-01/databases/scan',
      { runtimes: { ...CLUSTER, kubeconfig_path: '/tmp/try-this' } },
      expect.anything(),
    )
    // The form keeps what was typed.
    expect((wrapper.find('#db-kubeconfig').element as HTMLInputElement).value).toBe('/tmp/try-this')
  })

  it('says which runtime a partial scan could not search', async () => {
    const wrapper = await mount()
    vi.mocked(apiClient.post).mockResolvedValueOnce({
      data: { ...response(), scan_error: 'the Docker socket is gone' },
    } as never)
    await clickSectionButton(wrapper, 'Scan for databases')
    expect(wrapper.text()).toContain('the Docker socket is gone')

    vi.mocked(apiClient.post).mockResolvedValueOnce({ data: response() } as never)
    await clickSectionButton(wrapper, 'Scan for databases')
    expect(wrapper.text()).not.toContain('the Docker socket is gone')
  })

  it('reports a failed scan', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('could not reach the cluster'))
    const wrapper = await mount()
    await clickSectionButton(wrapper, 'Scan for databases')
    expect(wrapper.text()).toContain('could not reach the cluster')
  })

  it('turns a source off, and says when that fails', async () => {
    const wrapper = await mount()
    wrapper.findComponent(ToggleSwitch).vm.$emit('update:modelValue', false)
    await flushPromises()
    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/databases/sources',
      { runtime: 'kubernetes', namespace: 'shop', name: 'orders-db', included: false },
      expect.anything(),
    )

    vi.mocked(apiClient.put).mockRejectedValue(new Error('agent offline'))
    wrapper.findComponent(ToggleSwitch).vm.$emit('update:modelValue', true)
    await flushPromises()
    expect(wrapper.text()).toContain('agent offline')
  })

  it('saves a change to the selection mode', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    wrapper.findComponent({ name: 'BaseSegmented' }).vm.$emit('update:modelValue', 'selected')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/k3s-node-01/database-backup',
      expect.objectContaining({ selection: 'selected' }),
      expect.anything(),
    )
  })

  // The host no longer turns dumps off as a whole: it dumps what it includes,
  // and each schedule takes that or opts out. So there is no host-wide switch
  // to show, explain or send.
  it('offers no host-wide switch for database dumps', async () => {
    const wrapper = await mount()
    expect(wrapper.text()).not.toContain('Allowed')
    await startEditingSection(wrapper)

    expect(wrapper.text()).not.toContain('Allow schedules to dump databases')
    expect(wrapper.find('[aria-label="Help: allow database dumps"]').exists()).toBe(false)
    await clickSectionButton(wrapper, 'Save')

    const payload = vi.mocked(apiClient.put).mock.calls[0][1] as Record<string, unknown>
    expect('enabled' in payload).toBe(false)
  })

  it.each([
    ['how the agent reaches the cluster', 'running commands in a database pod is a privileged'],
    ['how the agent finds containers', 'assimilate.alexmohr.github.io/database=postgresql'],
    ["how the agent signs in to the host's server", 'stores no database password'],
    [
      "how the agent signs in to the host's MySQL or MariaDB",
      "reads it from that user's ~/.my.cnf",
    ],
    ["how the agent signs in to the host's MongoDB", 'only its path is stored here'],
    ["how the agent reads the host's SQLite files", 'reads the file in one transaction'],
    ['where the dumps are streamed from', 'holds one named pipe per database'],
  ])('explains %s when asked', async (label, text) => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    await wrapper.find(`[aria-label="Help: ${label}"]`).trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toContain(text)
  })

  it('offers no scan for an imported host', async () => {
    const wrapper = await mount({ canEdit: false })
    expect(wrapper.text()).not.toContain('Scan for databases')
  })

  // A schedule's own switch takes dumps; a host that includes no database
  // source has none to give. When so, the host's pane names the schedules
  // left without dumps.
  describe('schedules taking dumps a host includes no source for', () => {
    function sched(id: number, name: string, dumps: boolean): ScheduleRow {
      return { id, name, database_backup_enabled: dumps } as unknown as ScheduleRow
    }

    function blocked(): void {
      vi.mocked(apiClient.get).mockResolvedValue({
        data: response([source({ included: false })]),
      } as never)
    }

    it('names the one schedule asking and links to it', async () => {
      blocked()
      const wrapper = await mount({
        schedules: [sched(5, 'Nightly', true), sched(6, 'Weekly', false)],
      })
      const notice = wrapper.get('[data-testid="database-dump-asked"]')
      expect(notice.attributes('role')).toBe('status')
      expect(notice.get('.notice-bar-title').text()).toBe('1 schedule takes database dumps here')
      const links = notice.findAll('a.dump-asked-link')
      expect(links.map((l) => l.text())).toEqual(['Nightly'])
      expect(links[0].attributes('href')).toBe('/schedules/5')
      expect(notice.text().replace(/\s+/g, ' ')).toContain(
        'Nightly takes database dumps, but this host has no database source included',
      )
    })

    it('joins two schedules with "and"', async () => {
      blocked()
      const wrapper = await mount({
        schedules: [sched(5, 'Nightly', true), sched(6, 'Weekly', true)],
      })
      const notice = wrapper.get('[data-testid="database-dump-asked"]')
      expect(notice.get('.notice-bar-title').text()).toBe('2 schedules take database dumps here')
      expect(notice.text()).toContain('Nightly and Weekly take database dumps')
    })

    it('lists three or more with commas and a final "and"', async () => {
      blocked()
      const wrapper = await mount({
        schedules: [sched(5, 'Nightly', true), sched(6, 'Weekly', true), sched(7, 'Hourly', true)],
      })
      const notice = wrapper.get('[data-testid="database-dump-asked"]')
      expect(notice.text()).toContain('Nightly, Weekly and Hourly take database dumps')
      expect(notice.findAll('a.dump-asked-link').map((l) => l.attributes('href'))).toEqual([
        '/schedules/5',
        '/schedules/6',
        '/schedules/7',
      ])
    })

    it('names an unnamed schedule by its number', async () => {
      blocked()
      const wrapper = await mount({ schedules: [sched(9, '', true)] })
      expect(wrapper.get('a.dump-asked-link').text()).toBe('Schedule #9')
    })

    it('says nothing when no schedule asks for dumps', async () => {
      blocked()
      const wrapper = await mount({ schedules: [sched(5, 'Nightly', false)] })
      expect(wrapper.find('[data-testid="database-dump-asked"]').exists()).toBe(false)
    })

    it('says nothing without any schedules passed in', async () => {
      blocked()
      const wrapper = await mount()
      expect(wrapper.find('[data-testid="database-dump-asked"]').exists()).toBe(false)
    })

    it('says nothing once the host includes a source', async () => {
      const wrapper = await mount({ schedules: [sched(5, 'Nightly', true)] })
      expect(wrapper.find('[data-testid="database-dump-asked"]').exists()).toBe(false)
    })

    it('says nothing when the host was set up with every runtime off', async () => {
      vi.mocked(apiClient.get).mockResolvedValue({
        data: { ...response([], { runtimes: NO_RUNTIMES }), all_runtimes_off: true },
      } as never)
      const wrapper = await mount({ schedules: [sched(5, 'Nightly', true)] })
      expect(wrapper.find('[data-testid="database-dump-asked"]').exists()).toBe(false)
    })

    // A host that never found a source has none included either.
    it('also warns a host with no sources found', async () => {
      vi.mocked(apiClient.get).mockResolvedValue({ data: response([]) } as never)
      const wrapper = await mount({ schedules: [sched(5, 'Nightly', true)] })
      expect(wrapper.get('[data-testid="database-dump-asked"]').text()).toContain(
        'Scan for sources below and include at least one.',
      )
    })
  })

  it('folds the settings and each source to a line, and opens one source', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([
        source({ namespace: 'shop', name: 'orders', engine: 'postgresql', pod: null }),
        source({
          namespace: 'shop',
          name: 'gone',
          engine: null,
          kind: null,
          pod: null,
          included: false,
        }),
      ]),
    } as never)
    const wrapper = await mount()
    expect(wrapper.find('.disclosure-title').text()).toBe('Settings')
    expect(wrapper.find('.disclosure-body').isVisible()).toBe(false)
    expect(wrapper.find('.flush-caption').text()).toContain('Sources, 1 of 2 backed up')
    expect(wrapper.findAll('.fold-preview').map((p) => p.text())).toEqual([
      'PostgreSQL',
      'Not scanned',
    ])

    const rows = wrapper.findAll('tbody tr')
    await rows[0].find('.fold-toggle').trigger('click')
    expect(rows.map((row) => row.classes('fold-open'))).toEqual([true, false])
  })
})
