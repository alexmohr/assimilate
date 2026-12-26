// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { h } from 'vue'
import { renderWithPlugins } from '../test-utils'
import FileSourcesEditor from './FileSourcesEditor.vue'
import FileSourcesSection from './FileSourcesSection.vue'
import FileSourcesView from './FileSourcesView.vue'
import type { FileSet } from '../types/fileSet'
import type { HookCommand } from '../types/generated'

function fileSet(overrides: Partial<FileSet> = {}): FileSet {
  return {
    paths: '/etc\n\n/home',
    excludes: '*.cache',
    includes: '/home/keep',
    fileChangePatterns: '/data/wal/** ignore',
    preCommands: [{ command: 'systemctl stop app', timeout_seconds: null }],
    postCommands: [{ command: 'systemctl start app', timeout_seconds: 30 }],
    ...overrides,
  }
}

function button(wrapper: ReturnType<typeof renderWithPlugins>, label: string) {
  return wrapper.findAll('button').find((b) => b.text() === label)
}

/** The rows of the read-only view by title, each with the text it opens to, or "None". */
function viewGroups(wrapper: ReturnType<typeof renderWithPlugins>): Record<string, string> {
  return Object.fromEntries(
    wrapper.findAll('.flush-row').map((group) => {
      const body = group.find('.disclosure-body')
      const content = body.exists() ? body : group.find('.disclosure-count')
      return [group.find('.disclosure-title').text(), content.text().replace(/\s+/g, ' ').trim()]
    }),
  )
}

describe('FileSourcesView', () => {
  function mountView(props: Record<string, unknown> = {}) {
    return renderWithPlugins(FileSourcesView, {
      props: {
        paths: ['/etc', '/home'],
        excludes: ['*.cache'],
        includes: ['/home/keep'],
        fileChangePatternsRaw: '/data/wal/** ignore',
        preCommands: [{ command: 'systemctl stop app', timeout_seconds: null }],
        postCommands: [{ command: 'systemctl start app', timeout_seconds: 30 }],
        ...props,
      },
    })
  }

  it('shows every part of the file set under its own label', () => {
    const groups = viewGroups(mountView())
    expect(Object.keys(groups)).toEqual([
      'Backup paths',
      'Exclude patterns',
      'Include patterns',
      'File change patterns',
      'Pre-backup commands',
      'Post-backup commands',
    ])
    expect(groups['Backup paths']).toBe('/etc/home')
    expect(groups['Exclude patterns']).toBe('*.cache')
    expect(groups['Include patterns']).toBe('/home/keep')
    expect(groups['File change patterns']).toBe('/data/wal/** ignore')
  })

  it('says what a command without its own timeout runs under', () => {
    const groups = viewGroups(mountView({ inheritedTimeout: 'the host default (60s)' }))
    expect(groups['Pre-backup commands']).toContain('Timeout: the host default (60s)')
    expect(groups['Post-backup commands']).toContain('Timeout: 30 seconds')
    expect(viewGroups(mountView())['Pre-backup commands']).toContain(
      "Timeout: the schedule's hook command timeout",
    )
  })

  it('says so when a part is empty', () => {
    const groups = viewGroups(
      mountView({
        paths: [],
        excludes: [],
        includes: [],
        fileChangePatternsRaw: '',
        preCommands: [],
        postCommands: [],
      }),
    )
    expect(Object.values(groups)).toEqual(['None', 'None', 'None', 'None', 'None', 'None'])
  })

  it('offers nothing to open on an empty part', () => {
    const wrapper = mountView({ includes: [] })
    const group = wrapper.findAll('.flush-row')[2]
    expect(group.text()).toContain('Include patterns')
    expect(group.find('button').exists()).toBe(false)
  })

  it('starts folded, with a count and a one-line preview of each part', async () => {
    const wrapper = mountView({
      preCommands: [
        { command: '# stop it\n/opt/app/bin/stop --now', timeout_seconds: null },
        { command: 'sync', timeout_seconds: null },
      ],
    })
    const heads = wrapper.findAll('.disclosure-head')
    expect(heads.map((h) => h.attributes('aria-expanded'))).toEqual(Array(6).fill('false'))
    expect(wrapper.findAll('.disclosure-count').map((c) => c.text())).toEqual([
      '2',
      '1',
      '1',
      '1',
      '2',
      '1',
    ])
    expect(wrapper.findAll('.disclosure-preview').map((p) => p.text())).toEqual([
      '/etc, /home',
      '*.cache',
      '/home/keep',
      '/data/wal/**',
      'stop --now, sync',
      'systemctl start app',
    ])
    expect(wrapper.find('.path-item').isVisible()).toBe(false)

    await heads[0].trigger('click')
    expect(wrapper.find('.path-item').isVisible()).toBe(true)
  })

  it('starts with the commands open where a failed one led here', async () => {
    const wrapper = mountView()
    await wrapper.vm.$router.push({ query: { open: 'commands' } })
    const open = wrapper
      .findAll('.disclosure-head')
      .filter((head) => head.attributes('aria-expanded') === 'true')
    expect(open.map((head) => head.find('.disclosure-title').text())).toEqual([
      'Pre-backup commands',
      'Post-backup commands',
    ])

    // They still close.
    await open[0]?.trigger('click')
    expect(open[0]?.attributes('aria-expanded')).toBe('false')
  })

  it('lets a caller show the paths its own way', () => {
    const wrapper = renderWithPlugins(FileSourcesView, {
      props: {
        paths: ['/etc'],
        excludes: [],
        includes: [],
        fileChangePatternsRaw: '',
        preCommands: [],
        postCommands: [],
      },
      slots: { paths: () => h('p', { class: 'custom-paths' }, 'per host') },
    })
    expect(viewGroups(wrapper)['Backup paths']).toBe('per host')
    // No line sums up paths that differ per host, so these start open.
    expect(wrapper.find('.custom-paths').isVisible()).toBe(true)
    expect(wrapper.find('.disclosure-count').text()).toBe('None')
    expect(wrapper.find('.disclosure-preview').exists()).toBe(false)
  })
})

describe('FileSourcesEditor', () => {
  function mountEditor(props: Record<string, unknown> = {}, slots: Record<string, unknown> = {}) {
    return renderWithPlugins(FileSourcesEditor, {
      props: {
        idPrefix: 'test',
        paths: '/etc',
        excludes: '*.cache',
        includes: '',
        fileChangePatterns: '',
        preCommands: [],
        postCommands: [],
        'onUpdate:paths': () => {},
        'onUpdate:excludes': () => {},
        'onUpdate:includes': () => {},
        'onUpdate:fileChangePatterns': () => {},
        'onUpdate:preCommands': () => {},
        'onUpdate:postCommands': () => {},
        ...props,
      },
      slots,
    })
  }

  it('labels each field, under ids from the given prefix', () => {
    const wrapper = mountEditor()
    for (const [id, label] of [
      ['test-paths', 'Backup paths'],
      ['test-excludes', 'Exclude patterns'],
      ['test-includes', 'Include patterns'],
    ]) {
      expect(wrapper.find(`label[for="${id}"]`).text()).toBe(label)
      expect(wrapper.find(`textarea#${id}`).exists()).toBe(true)
    }
  })

  it('starts from the values it was given', () => {
    const wrapper = mountEditor()
    expect((wrapper.find('#test-paths').element as HTMLTextAreaElement).value).toBe('/etc')
    expect((wrapper.find('#test-excludes').element as HTMLTextAreaElement).value).toBe('*.cache')
  })

  it.each([
    ['#test-paths', 'paths', '/srv'],
    ['#test-excludes', 'excludes', '*.tmp'],
    ['#test-includes', 'includes', '/home/keep'],
  ])('writes an edit of %s back through its own model', async (selector, model, value) => {
    const wrapper = mountEditor()
    await wrapper.find(selector).setValue(value)
    expect(wrapper.emitted(`update:${model}`)?.at(-1)?.[0]).toBe(value)
  })

  // Include patterns are exceptions carved out of the excludes, so the field
  // says so rather than reading as an unrelated second list.
  it('describes the include patterns as exceptions to the excludes', () => {
    const field = mountEditor().find('#test-includes').element.parentElement!
    expect(field.textContent).toContain(
      'Checked first: a path matching one of these is backed up even if an exclude covers it.',
    )
  })

  it('uses the dedicated editor for file change patterns', async () => {
    const wrapper = mountEditor()
    const editor = wrapper.findComponent({ name: 'FileChangePatternsEditor' })
    expect(editor.exists()).toBe(true)
    await editor.vm.$emit('update:modelValue', '**/*.log')
    expect(wrapper.emitted('update:fileChangePatterns')?.at(-1)?.[0]).toBe('**/*.log')
  })

  // `*` stops at `/` here, unlike borg's own patterns, so the hint says so.
  it('explains the file change pattern syntax on request', async () => {
    const wrapper = mountEditor()
    await wrapper.find('[aria-label="Help: file change patterns"]').trigger('click')
    const hint = wrapper.find('.help-hint-pop').text()
    expect(hint).toContain('matched against the full warning message')
    expect(hint).toContain('/data/wal/**')
  })

  it('offers one pre and one post command list, each with its own name and example', () => {
    const editors = mountEditor({ defaultTimeoutSeconds: 90 }).findAllComponents({
      name: 'CommandListEditor',
    })
    expect(editors.map((e) => e.props('ariaLabel'))).toEqual([
      'Pre-backup commands',
      'Post-backup commands',
    ])
    expect(editors.map((e) => e.props('placeholder'))).toEqual([
      'e.g. systemctl stop myapp',
      'e.g. systemctl start myapp',
    ])
    expect(editors.map((e) => e.props('defaultTimeoutSeconds'))).toEqual([90, 90])
  })

  it.each([
    [0, 'preCommands'],
    [1, 'postCommands'],
  ])('writes the command list at %i back through %s', async (index, model) => {
    const wrapper = mountEditor()
    const next: HookCommand[] = [{ command: 'echo hi', timeout_seconds: null }]
    await wrapper
      .findAllComponents({ name: 'CommandListEditor' })
      [index].vm.$emit('update:modelValue', next)
    expect(wrapper.emitted(`update:${model}`)?.at(-1)?.[0]).toEqual(next)
  })

  it('lets a caller swap the paths textarea for its own fields', () => {
    const wrapper = mountEditor({}, { paths: () => h('div', { class: 'per-host' }, 'fields') })
    expect(wrapper.find('#test-paths').exists()).toBe(false)
    expect(wrapper.find('.per-host').text()).toBe('fields')
    // The rest of the form stays as it is.
    expect(wrapper.find('#test-excludes').exists()).toBe(true)
  })
})

describe('FileSourcesSection', () => {
  function mountSection(props: Record<string, unknown> = {}, slots: Record<string, unknown> = {}) {
    return renderWithPlugins(FileSourcesSection, {
      props: { value: fileSet(), ...props },
      slots,
    })
  }

  it('shows the saved values, parsed, with an Edit button', () => {
    const wrapper = mountSection({ lede: 'What this host backs up.' })
    expect(wrapper.find('.pane-lede').text()).toBe('What this host backs up.')
    const view = wrapper.findComponent({ name: 'FileSourcesView' })
    // Blank lines are kept in the text but are not paths.
    expect(view.props('paths')).toEqual(['/etc', '/home'])
    expect(view.props('excludes')).toEqual(['*.cache'])
    expect(view.props('includes')).toEqual(['/home/keep'])
    expect(view.props('fileChangePatternsRaw')).toBe('/data/wal/** ignore')
    expect(button(wrapper, 'Edit')).toBeDefined()
    expect(wrapper.findComponent({ name: 'FileSourcesEditor' }).exists()).toBe(false)
  })

  it('hides the Edit button for a set that cannot be edited', () => {
    expect(button(mountSection({ canEdit: false }), 'Edit')).toBeUndefined()
  })

  it('opens the form on the saved values, as typed', async () => {
    const wrapper = mountSection()
    await button(wrapper, 'Edit')!.trigger('click')
    expect((wrapper.find('#file-sources-paths').element as HTMLTextAreaElement).value).toBe(
      '/etc\n\n/home',
    )
    expect(wrapper.findComponent({ name: 'FileSourcesView' }).exists()).toBe(false)
  })

  it('emits the edited set on Save and stays open until the caller closes it', async () => {
    const wrapper = mountSection()
    await button(wrapper, 'Edit')!.trigger('click')
    await wrapper.find('#file-sources-excludes').setValue('*.tmp')
    await wrapper
      .findAllComponents({ name: 'CommandListEditor' })[0]
      .vm.$emit('update:modelValue', [])
    await button(wrapper, 'Save')!.trigger('click')

    expect(wrapper.emitted('save')).toEqual([
      [{ ...fileSet(), excludes: '*.tmp', preCommands: [] }],
    ])
    // A save can fail; the form waits for the caller's word.
    expect(wrapper.find('#file-sources-excludes').exists()).toBe(true)
    ;(wrapper.vm as unknown as { close: () => void }).close()
    await wrapper.vm.$nextTick()
    expect(wrapper.find('#file-sources-excludes').exists()).toBe(false)
  })

  it('drops the edits on Cancel and reopens on the saved values', async () => {
    const wrapper = mountSection()
    await button(wrapper, 'Edit')!.trigger('click')
    await wrapper.find('#file-sources-excludes').setValue('*.tmp')
    await button(wrapper, 'Cancel')!.trigger('click')

    expect(wrapper.emitted('save')).toBeUndefined()
    expect(wrapper.findComponent({ name: 'FileSourcesView' }).props('excludes')).toEqual([
      '*.cache',
    ])

    await button(wrapper, 'Edit')!.trigger('click')
    expect((wrapper.find('#file-sources-excludes').element as HTMLTextAreaElement).value).toBe(
      '*.cache',
    )
  })

  it('does not change the saved command lists while they are edited', async () => {
    const value = fileSet()
    const wrapper = mountSection({ value })
    await button(wrapper, 'Edit')!.trigger('click')
    await wrapper
      .findAllComponents({ name: 'CommandListEditor' })[1]
      .vm.$emit('update:modelValue', [])
    await button(wrapper, 'Cancel')!.trigger('click')
    expect(value.postCommands).toEqual([{ command: 'systemctl start app', timeout_seconds: 30 }])
  })

  it('does not offer to save a command timeout that is not a number', async () => {
    const wrapper = mountSection()
    await button(wrapper, 'Edit')!.trigger('click')
    expect(button(wrapper, 'Save')!.attributes('disabled')).toBeUndefined()
    await wrapper.find('.duration input').setValue('')
    expect(button(wrapper, 'Save')!.attributes('disabled')).toBeDefined()
  })

  it('shows the error and locks the buttons while saving', async () => {
    const wrapper = mountSection()
    await button(wrapper, 'Edit')!.trigger('click')
    await wrapper.setProps({ saving: true, error: 'Failed to save' })
    expect(wrapper.find('.form-error').text()).toBe('Failed to save')
    expect(button(wrapper, 'Cancel')!.attributes('disabled')).toBeDefined()
    expect(button(wrapper, 'Saving...')!.attributes('disabled')).toBeDefined()
  })

  it('passes the inherited command timeout to the view and the form', async () => {
    const wrapper = mountSection({
      defaultTimeoutSeconds: 120,
      inheritedTimeout: 'the host default (120s)',
    })
    expect(wrapper.findComponent({ name: 'FileSourcesView' }).props('inheritedTimeout')).toBe(
      'the host default (120s)',
    )
    await button(wrapper, 'Edit')!.trigger('click')
    expect(
      wrapper.findComponent({ name: 'FileSourcesEditor' }).props('defaultTimeoutSeconds'),
    ).toBe(120)
  })

  it('swaps in per-host paths through its slots, in both the view and the form', async () => {
    const wrapper = mountSection(
      {},
      {
        viewPaths: () => h('dl', { class: 'per-host-view' }, 'host-01: /data'),
        editPaths: () => h('div', { class: 'per-host-edit' }, 'per-host fields'),
      },
    )
    expect(wrapper.find('.per-host-view').text()).toBe('host-01: /data')
    expect(wrapper.find('.paths-list').text()).not.toContain('/etc')

    await button(wrapper, 'Edit')!.trigger('click')
    expect(wrapper.find('.per-host-edit').text()).toBe('per-host fields')
    expect(wrapper.find('#file-sources-paths').exists()).toBe(false)
  })

  it('shows a footnote under the saved values from its hint slot', () => {
    const wrapper = mountSection({}, { hint: () => 'Global excludes apply too.' })
    expect(wrapper.find('p.field-hint').text()).toBe('Global excludes apply too.')
  })

  function openTitles(wrapper: ReturnType<typeof renderWithPlugins>): string[] {
    return wrapper
      .findAll('.disclosure-head[aria-expanded="true"]')
      .map((head) => head.find('.disclosure-title').text())
  }

  function head(wrapper: ReturnType<typeof renderWithPlugins>, title: string) {
    return wrapper.findAll('.disclosure-head').find((h) => h.text().startsWith(title))!
  }

  it('keeps the rows of the view when editing, with the open ones still open', async () => {
    const wrapper = mountSection()
    const titles = () => wrapper.findAll('.disclosure-title').map((t) => t.text())
    const shown = titles()
    for (const title of shown) await head(wrapper, title).trigger('click')
    await head(wrapper, 'Backup paths').trigger('click')
    await button(wrapper, 'Edit')!.trigger('click')
    expect(titles()).toEqual(shown)
    expect(openTitles(wrapper)).toEqual(shown.slice(1))

    await head(wrapper, 'Include patterns').trigger('click')
    expect(wrapper.find('#file-sources-includes').isVisible()).toBe(false)
    await button(wrapper, 'Cancel')!.trigger('click')
    expect(openTitles(wrapper)).toEqual([])
  })

  it('opens the commands for editing where a failed one led here', async () => {
    const wrapper = mountSection()
    await wrapper.vm.$router.push({ query: { open: 'commands' } })
    await button(wrapper, 'Edit')!.trigger('click')
    expect(openTitles(wrapper)).toEqual(['Pre-backup commands', 'Post-backup commands'])
  })

  it('starts a file set without paths at its paths', async () => {
    const wrapper = mountSection({ value: fileSet({ paths: '' }) })
    await button(wrapper, 'Edit')!.trigger('click')
    expect(openTitles(wrapper)).toEqual(['Backup paths'])
  })

  it('marks what was changed and counts it beside Save', async () => {
    const wrapper = mountSection()
    await button(wrapper, 'Edit')!.trigger('click')
    const status = wrapper.find('.edit-status')
    expect(status.text()).toBe('No changes')
    await wrapper.find('#file-sources-excludes').setValue('*.tmp')
    expect(status.text()).toBe('1 part changed, not saved')
    await wrapper
      .findAllComponents({ name: 'CommandListEditor' })[1]
      .vm.$emit('update:modelValue', [])
    expect(status.text()).toBe('2 parts changed, not saved')
    expect(head(wrapper, 'Exclude patterns').find('.badge').text()).toBe('Edited')
    expect(head(wrapper, 'Backup paths').find('.badge').exists()).toBe(false)
    expect(head(wrapper, 'Post-backup commands').find('.disclosure-count').text()).toBe('None')
  })

  it('keeps paths shown by the caller open or closed as they were', async () => {
    const wrapper = mountSection(
      {},
      { viewPaths: () => h('div', 'per-host list'), editPaths: () => h('div', 'per-host fields') },
    )
    // They fit no preview line, so the row starts open, and stays so.
    await button(wrapper, 'Edit')!.trigger('click')
    expect(openTitles(wrapper)).toEqual(['Backup paths'])
    await button(wrapper, 'Cancel')!.trigger('click')

    await head(wrapper, 'Backup paths').trigger('click')
    await button(wrapper, 'Edit')!.trigger('click')
    expect(openTitles(wrapper)).toEqual([])
  })

  it('does not count changes when the caller edits the paths itself', async () => {
    const wrapper = mountSection({}, { editPaths: () => h('div', 'per-host fields') })
    await button(wrapper, 'Edit')!.trigger('click')
    await wrapper.find('#file-sources-excludes').setValue('*.tmp')
    expect(wrapper.find('.edit-status').text()).toBe('')
  })

  it('offers to back up an include pattern that lies outside every backup path', async () => {
    const wrapper = mountSection({ value: fileSet({ paths: '/home', includes: '' }) })
    await button(wrapper, 'Edit')!.trigger('click')
    await wrapper.find('#file-sources-includes').setValue('/etc\n/srv/*/keep')
    expect(head(wrapper, 'Include patterns').find('.badge').text()).toBe('2 warnings')
    const warnings = wrapper.findAll('[data-testid="include-outside-paths"]')
    expect(warnings[0].text()).toContain('/etc is not inside any backup path')
    // A wildcard is no folder to back up.
    expect(warnings[1].find('button').exists()).toBe(false)

    await warnings[0].find('button').trigger('click')
    expect(wrapper.find<HTMLTextAreaElement>('#file-sources-paths').element.value).toBe(
      '/home\n/etc',
    )
    expect(wrapper.find('#file-sources-paths').isVisible()).toBe(true)
    expect(wrapper.find<HTMLTextAreaElement>('#file-sources-includes').element.value).toBe(
      '/srv/*/keep',
    )
    expect(head(wrapper, 'Include patterns').find('.badge').text()).toBe('1 warning')
  })

  it('says on the folded row which commands keep the form from saving', async () => {
    const wrapper = mountSection({
      value: fileSet({ preCommands: [{ command: 'sync', timeout_seconds: NaN }] }),
    })
    await button(wrapper, 'Edit')!.trigger('click')
    expect(head(wrapper, 'Pre-backup commands').find('.badge').text()).toBe('Invalid timeout')
    expect(button(wrapper, 'Save')!.attributes('disabled')).toBeDefined()
  })
})
