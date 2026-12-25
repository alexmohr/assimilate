// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import {
  ENGINE_LABELS,
  NO_RUNTIMES,
  RUNTIME_LABELS,
  formProblem,
  hostPortProblem,
  runtimeForm,
  runtimePreviews,
  runtimeSummaries,
  searchedPlaces,
  runtimesFromForm,
  sourceKey,
  sourceName,
  sourcePlace,
  sqliteFiles,
} from './databaseRuntimes'
import type { AgentDatabaseSourceResponse, DatabaseRuntimes } from '../types/generated'

const NONE: DatabaseRuntimes = NO_RUNTIMES

function source(overrides: Partial<AgentDatabaseSourceResponse>): AgentDatabaseSourceResponse {
  return {
    runtime: 'kubernetes',
    namespace: 'shop',
    name: 'orders-db',
    included: true,
    kind: 'cnpg_cluster',
    engine: 'postgresql',
    pod: 'orders-db-2',
    container: 'postgres',
    databases: [],
    last_error: null,
    last_scanned_at: null,
    ...overrides,
  }
}

describe('runtime settings', () => {
  it('round-trip through the form, empty text becoming the defaults', () => {
    const saved: DatabaseRuntimes = {
      kubernetes: true,
      kubeconfig_path: '/etc/assimilate/kubeconfig',
      docker: true,
      docker_socket: null,
      host: true,
      host_os_user: 'pgadmin',
      host_socket_dir: null,
      host_port: 5433,
      host_bin_dir: '/usr/lib/postgresql/16/bin',
      host_mysql: {
        enabled: true,
        engine: 'mariadb',
        os_user: 'mysql',
        socket: '/run/mysqld/mysqld.sock',
        port: 3307,
        bin_dir: null,
      },
      host_mongodb: {
        enabled: true,
        os_user: null,
        port: 27018,
        config_file: '/etc/assimilate/mongodump.yaml',
        bin_dir: '/opt/mongodb/bin',
      },
      host_sqlite: {
        enabled: true,
        os_user: 'app',
        files: ['/srv/app/app.db', '/srv/wiki/wiki.sqlite3'],
        bin_dir: null,
      },
    }
    expect(runtimesFromForm(runtimeForm(saved))).toEqual(saved)
    expect(runtimeForm(saved).hostSqliteFiles).toBe('/srv/app/app.db\n/srv/wiki/wiki.sqlite3')
    expect(runtimeForm(NONE).hostPort).toBe('')

    const typed = { ...runtimeForm(NONE), dockerSocket: '  ', hostPort: ' 70000 ' }
    expect(runtimesFromForm(typed)).toMatchObject({ docker_socket: null, host_port: 70000 })
  })

  it('take a port only as a whole number in range, or empty for the default', () => {
    expect(hostPortProblem('')).toBeNull()
    expect(hostPortProblem(' 5433 ')).toBeNull()
    expect(hostPortProblem('65535')).toBeNull()
    for (const typed of ['abc', '54.3', '0', '65536', '-1', '5e3']) {
      expect(hostPortProblem(typed)).toContain('whole number from 1 to 65535')
    }
  })

  it('summarize what each runtime does', () => {
    expect(runtimeSummaries(NONE).map((s) => s.value)).toEqual([
      'Not searched',
      'Not searched',
      'Not dumped',
    ])

    const on = runtimeSummaries({
      ...NONE,
      kubernetes: true,
      docker: true,
      docker_socket: '/run/podman/podman.sock',
      host: true,
    })
    expect(on[0]).toEqual({
      label: 'Kubernetes cluster',
      value: 'Searched with the agent default kubeconfig',
      mono: false,
    })
    expect(on[1]).toEqual({
      label: 'Docker or Podman containers',
      value: '/run/podman/podman.sock',
      mono: true,
    })
    expect(on[2]?.value).toBe('Dumped as postgres')

    const host = runtimeSummaries({
      ...NONE,
      host: true,
      host_os_user: 'pgadmin',
      host_socket_dir: '/var/run/postgresql',
      host_port: 5433,
      host_bin_dir: '/opt/pg/bin',
    })
    expect(host[2]?.value).toBe(
      'Dumped as pgadmin through /var/run/postgresql on port 5433 with /opt/pg/bin',
    )
  })
})

describe('runtimePreviews', () => {
  it('says Off for every place that is off', () => {
    expect(new Set(Object.values(runtimePreviews(runtimeForm(NONE))))).toEqual(new Set(['Off']))
  })

  it('sums up each place that is on, from what the form holds', () => {
    const previews = runtimePreviews({
      ...runtimeForm(NONE),
      kubernetes: true,
      docker: true,
      dockerSocket: '/run/podman/podman.sock',
      host: true,
      hostPort: '5433',
      hostMysql: true,
      hostMongodb: true,
      hostMongodbConfigFile: '/etc/mongo.yaml',
      hostSqlite: true,
      hostSqliteFiles: '/a.db\n/b.db',
    })
    expect(previews).toEqual({
      kubernetes: 'Searched with the agent default kubeconfig',
      docker: '/run/podman/podman.sock',
      postgresql: 'Dumped as postgres on port 5433',
      mysql: 'Dumped as root',
      mongodb: 'Dumped as root with the server named in /etc/mongo.yaml',
      sqlite: '2 files dumped as root',
    })
  })

  it('says what is wrong with a port that is folded away', () => {
    const form = { ...runtimeForm(NONE), host: true, hostPort: 'abc' }
    expect(runtimePreviews(form).postgresql).toContain('must be a whole number')
  })
})

describe('host SQLite files', () => {
  it('are listed one per line, blank lines dropped', () => {
    expect(sqliteFiles(' /srv/app/app.db \n\n/srv/x.db\n')).toEqual([
      '/srv/app/app.db',
      '/srv/x.db',
    ])
    expect(sqliteFiles('')).toEqual([])
  })

  it('must name at least one absolute path once turned on', () => {
    const form = { ...runtimeForm(NONE), hostSqliteFiles: 'app.db' }
    expect(formProblem(form)).toBeNull()
    expect(formProblem({ ...form, hostSqlite: true })).toBe(
      'A SQLite database file is named by its absolute path, not "app.db".',
    )
    expect(formProblem({ ...form, hostSqlite: true, hostSqliteFiles: ' \n ' })).toBe(
      'Name at least one SQLite database file to dump.',
    )
    expect(formProblem({ ...form, hostSqlite: true, hostSqliteFiles: '/srv/app.db' })).toBeNull()
  })

  it('get a summary line once turned on', () => {
    const sqlite = (files: string[], osUser: string | null, binDir: string | null) =>
      runtimeSummaries({
        ...NONE,
        host_sqlite: { enabled: true, os_user: osUser, files, bin_dir: binDir },
      }).at(-1)
    expect(sqlite(['/srv/app.db'], null, null)).toEqual({
      label: 'SQLite on this host',
      value: '1 file dumped as root',
      mono: false,
    })
    expect(sqlite(['/a.db', '/b.db'], 'app', '/opt/sqlite/bin')?.value).toBe(
      '2 files dumped as app with /opt/sqlite/bin',
    )
    expect(runtimeSummaries(NONE).some((line) => line.label === 'SQLite on this host')).toBe(false)
  })
})

describe('host MySQL, MariaDB and MongoDB', () => {
  it('get a summary line once they are turned on', () => {
    const lines = runtimeSummaries({
      ...NONE,
      host_mysql: {
        ...NONE.host_mysql,
        enabled: true,
        engine: 'mariadb',
        socket: '/run/mysqld/mysqld.sock',
        port: 3307,
        bin_dir: '/opt/mariadb/bin',
      },
      host_mongodb: {
        ...NONE.host_mongodb,
        enabled: true,
        os_user: 'mongodb',
        port: 27018,
        bin_dir: '/opt/mongodb/bin',
      },
    })
    expect(lines.map((line) => line.label).slice(3)).toEqual([
      'MariaDB on this host',
      'MongoDB on this host',
    ])
    expect(lines[3]?.value).toBe(
      'Dumped as root through /run/mysqld/mysqld.sock on port 3307 with /opt/mariadb/bin',
    )
    expect(lines[4]?.value).toBe(
      'Dumped as mongodb on port 27018 with the tools in /opt/mongodb/bin',
    )

    const named = runtimeSummaries({
      ...NONE,
      host_mongodb: {
        ...NONE.host_mongodb,
        enabled: true,
        port: 27018,
        config_file: '/etc/assimilate/mongodump.yaml',
      },
    })
    expect(named[3]?.value).toBe(
      'Dumped as root with the server named in /etc/assimilate/mongodump.yaml',
    )
  })

  it('have their ports checked only while they are on', () => {
    const form = {
      ...runtimeForm(NONE),
      hostPort: 'x',
      hostMysqlPort: '99999',
      hostMongodbPort: 'abc',
    }
    expect(formProblem(form)).toBeNull()
    expect(formProblem({ ...form, hostMysql: true, hostMysqlEngine: 'mariadb' })).toBe(
      'The MariaDB port must be a whole number from 1 to 65535, not "99999".',
    )
    expect(formProblem({ ...form, hostMongodb: true })).toContain('The MongoDB port')
    expect(formProblem({ ...form, host: true })).toContain('The PostgreSQL port')
    expect(formProblem({ ...form, hostMongodb: true, hostMongodbPort: '27018' })).toBeNull()
  })

  it('refuse a MySQL or MariaDB server given both a socket and a port', () => {
    const form = {
      ...runtimeForm(NONE),
      hostMysqlEngine: 'mariadb' as const,
      hostMysqlSocket: '/run/mysqld/mysqld.sock',
      hostMysqlPort: '3307',
    }
    expect(formProblem(form)).toBeNull()
    expect(formProblem({ ...form, hostMysql: true })).toBe(
      'Give the MariaDB server a socket or a port, not both.',
    )
    expect(formProblem({ ...form, hostMysql: true, hostMysqlPort: ' ' })).toBeNull()
    expect(formProblem({ ...form, hostMysql: true, hostMysqlSocket: '' })).toBeNull()
  })

  it('are sources named after their engine', () => {
    const host = (name: string) => sourceName({ runtime: 'host', namespace: '', name })
    expect(host('mariadb')).toBe('MariaDB on this host')
    expect(host('mongodb')).toBe('MongoDB on this host')
    expect(host('sqlite')).toBe('SQLite on this host')
    expect(host('unknown')).toBe('PostgreSQL on this host')
  })
})

describe('sources', () => {
  it('are named and placed the way their runtime calls them', () => {
    const pod = source({})
    expect([sourceKey(pod), sourceName(pod), sourcePlace(pod)]).toEqual([
      'kubernetes:shop/orders-db',
      'shop/orders-db',
      'orders-db-2 (postgres)',
    ])

    const loose = source({ runtime: 'docker', namespace: '', name: 'wiki-db', pod: 'wiki-db' })
    expect([sourceName(loose), sourcePlace(loose)]).toEqual(['wiki-db', 'container wiki-db'])
    expect(sourceName(source({ runtime: 'docker', namespace: 'shop', name: 'db' }))).toBe('shop/db')

    const host = source({ runtime: 'host', namespace: '', name: 'postgresql', pod: '' })
    expect([sourceName(host), sourcePlace(host)]).toEqual([
      'PostgreSQL on this host',
      'as postgres',
    ])
    expect(sourcePlace({ ...host, pod: '/run/pg' })).toBe('as postgres through /run/pg')
  })

  it('have no place before any scan has seen them', () => {
    expect(sourcePlace(source({ pod: null }))).toBeNull()
  })

  it('names every engine', () => {
    expect(Object.values(ENGINE_LABELS)).toEqual([
      'PostgreSQL',
      'MySQL',
      'MariaDB',
      'MongoDB',
      'SQLite',
      'Redis',
      'Valkey',
      'InfluxDB 2',
      'InfluxDB 1',
    ])
  })

  it('names every runtime', () => {
    expect(Object.values(RUNTIME_LABELS)).toEqual(['Kubernetes', 'Docker', 'Host'])
  })
})

describe('searchedPlaces', () => {
  it('names every place that is turned on, or says there is none', () => {
    const form = runtimeForm(NO_RUNTIMES)
    expect(searchedPlaces(form)).toBe('Searches nowhere')
    expect(
      searchedPlaces({ ...form, docker: true, hostMysql: true, hostMysqlEngine: 'mariadb' }),
    ).toBe('Docker or Podman containers, MariaDB')
  })
})
