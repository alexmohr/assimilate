<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# UI Design Skill

Use when:

* adding or changing anything a user sees — a view, a panel, a dialog, a form,
  a table, a chart, a state message
* writing CSS anywhere under `frontend/src/`
* choosing between building something and reusing something

For the code rules that apply to the same files (typing, lint, build, test),
see `skills/frontend/SKILL.md`.

A change to what a page looks like also changes the documentation and website
screenshots that show it: the capture job recaptures them on `main` after the
merge, as `skills/screenshots/SKILL.md` describes. Do not commit images.

## The rule

**Reuse before you write.** Every visual constant is a token, and every
recurring shape is either a class in `frontend/src/style.css` or a component in
`frontend/src/components/`. Read the catalogue below before adding a rule to a
scoped `<style>` block.

A scoped `<style>` block is for what is genuinely unique to that component: its
own layout, its own one-off elements. It is not the place for a button, a
panel, a badge, a table, a form field, a breadcrumb, an empty state, or a
spinner — those already exist.

Three tests enforce this and fail CI:

| Test | Fails when |
| --- | --- |
| `design-tokens.test.ts` | a literal `font-size`, `border-radius`, `transition` duration or spacing value, or a `var()` naming a token that does not exist |
| `shared-components.test.ts` | a scoped rule re-declares a property a shared class already sets, two scoped stylesheets declare the same rule verbatim, a shared `@keyframes` is redefined locally, or a class used in a template resolves to no rule anywhere |
| `ui-conventions.test.ts` | a text control without `.input`, an icon outside the size set, a glyph (entity or literal character) instead of an icon, an ellipsis character in a busy label, a `.state-msg` used as a block-level empty state, a `<table>` outside `.table-wrap`, a `.badge` carrying `.badge-dot` itself, a Title Case label, or a view over 1,800 lines |

`styles/contrast.test.ts` checks every foreground/background token pair against
WCAG AA (4.5:1). Three pairs are known failures marked `it.fails` — light
`--success` on base, and white on dark `--accent` and dark `--danger`. Fixing a
token means flipping its case from `it.fails` to a passing assertion.

## Design tokens

All visual constants live in `frontend/src/style.css`.

* **Spacing** — `--space-1` … `--space-10`
  (2, 4, 6, 8, 12, 16, 20, 24, 32, 48px). Every `padding`, `margin` and `gap`
  comes from this ladder; a raw `rem` in one of those properties fails CI. The
  scale is tight at the bottom because chips and badges genuinely need sub-4px
  insets. Other units stay legal where they are not spacing on the grid: a
  hairline is `px`, a centred block is `auto`.
* **Type scale** — `--fs-2xs` `--fs-xs` `--fs-sm` `--fs-base` `--fs-md`
  `--fs-lg` `--fs-xl`, plus `--fs-2xl` / `--fs-3xl` for decorative numerals
  only (error codes, score rings). Never a literal `rem`. The `--fs-*` name is
  deliberate: Tailwind's theme owns `--text-*` to drive its `text-*` utilities,
  so a same-named token here would resolve differently depending on whether it
  was reached through `var()` or through a utility class.
* **Radius** — `--radius-sm`, `--radius`, `--radius-pill`. Literal `50%` (a
  circle) and `0` (a deliberate square edge) are the only exceptions.
* **Duration** — `--duration-fast` (0.1s), `--duration-base` (0.15s, the
  default for hover and state feedback), `--duration-slow` (0.3s),
  `--duration-value` (0.4s, for progress fills and chart sweeps). Keyframe
  `animation` timings are exempt; `transition` is not.
* **Colour** — every colour comes from a token defined in both `:root` and
  `.dark`. A `var(--x, fallback)` with a hardcoded fallback is a bug: if `--x`
  exists the fallback is dead, and if it does not the value silently stops
  following the theme.
* **Focus** — one `:focus-visible` rule in `@layer base` covers every control,
  wrapped in `:where()` so it carries zero specificity. Do not add per-component
  focus styling. `outline: none` on `:focus` is safe because the global rule
  targets `:focus-visible`.
* **Motion** — `@media (prefers-reduced-motion: reduce)` in `@layer base`
  neutralises every animation and transition. Do not add motion that bypasses
  it.

## Page and layout

* **Page head** — `.page-header` with `.page-title`, `.header-actions` for the
  buttons on the right, `.page-description` for a sentence under it.
* **Toolbar** — `.toolbar` above a list, holding `.search-input`,
  `.filter-toggle` (with `.filter-badge` when a filter is applied) and
  `SortControls`.
* **Filter panel** — `.filters` containing `.filter-row` > `.filter-group` >
  `.filter-label`; `.row-count` for the result tally.
* **Overview lists** — every list page (agents, schedules, dependencies,
  repositories, tunnels, notification channels) shows its items as rows in
  grouped panels, never as a card grid. `.list-stack` holds the groups;
  `.list-group` is one group (`--menus` when its rows carry an
  `OverflowMenu`, so the menu is not clipped), set its columns once with
  `--list-cols` in the view's scoped CSS; `.list-group-header` >
  `.list-group-title` / `.list-group-count` / `.list-group-aside`;
  `.list-cols` for the column heads; `.list-row` one item (a link, or
  `.list-row--link`), with `.list-row-main` holding a `.status-dot` and a
  `.list-row-text` of `.list-row-name` over `.list-row-sub`, then `.list-row-chips`,
  `.list-row-value` and `.list-row-chevron`; `.list-more` for "Show N more".
  On a phone the row stacks into short lines: `.list-wide-only` hides a
  column there, `.list-narrow-only` shows the summary that replaces it. No
  buttons or switches on an overview row: the row opens the item, and actions
  without a detail page go in the row's `OverflowMenu`. Counted filters are
  `.filter-pills` > `.filter-pill`, rendered by `FilterPills` where each pill
  is a value with a count; a one-line call-out above a list is `.notice-bar` (`--danger`).
* **Card list** — `.card-grid`, a responsive auto-fill grid that collapses on
  narrow viewports; left only where a detail page lists a few related items
  (a repository's schedules).
* **Two-pane archive screens** — `ArchiveBrowserLayout`, with `narrow-list`
  when the list pane is a fixed narrow column.
* **Surfaces** — `.panel` is the one card surface, for a list container and a
  settings block alike: `.panel--sectioned` for the ruled-header/flush-body
  variant, `.panel-header` + `.panel-title` (sentence case, primary ink),
  `.panel-title--truncate` when the heading shares its row with controls,
  `.panel-actions` for more than one button in that row, and `.panel-stack`
  for a column of panels. Inside one, `.info-grid` (`dt`/`dd` rows) is the
  key/value block and `.info-actions` the ruled footer. There is no second
  surface: `.info-card` and its uppercase `.info-title` are retired and
  rejected by CI. Uppercase survives only as `.group-label`.
* **Detail pages** — `DetailHeader` is the identity block above the tab strip
  (`name`, `mono`, `subtitle`, plus `badges` / `meta` / `actions` / `footer`
  slots), with `OverflowMenu` for everything the header does not promote to
  its one accented action. Agents, schedules and repositories all use it.
* **Settings tabs** — a tab whose content is itself sectioned gets a
  `.settings-tab` rail. The rail names the section, so the pane does not
  repeat it: a pane opens with `.pane-head` holding a section's `HelpHint`
  (see Components → Structure and navigation, below) and the action that
  applies to the whole of it, with `.pane-head--end` when the `HelpHint` is
  the row's only content, so it sits at the trailing edge rather than
  `space-between`'s default leading one. It renders its fields straight into
  `.settings-pane`, and reaches for `.pane-section` (+ `.pane-section-head` or
  a bare `.group-label`) only when it genuinely holds more than one group.
* **Settings rows** — every setting inside such a pane is a `PaneRow`, never
  the markup by hand: `title` (+ `label-for` where it labels one control),
  `help` and its `#help` slot for the `HelpHint`, `hint` only for a unit or a
  default, and the control itself as the default slot. `#titleAside` puts a
  secondary control on the title's row, `#titleExtra` adds to the title
  itself (a `.required` asterisk). There is no second shape - a pane that
  reaches for a bare `.field`, a `.field-inline` or a `.form-grid` is why the
  same kind of setting used to sit beside its label on one pane and under it
  on the next, and two panes that wrote the same toggle row by hand tripped
  the duplicate-code check. `stack` is the one variant: a control that is an
  editor (a textarea, a pattern list, a cron builder, a block per agent, a run
  of fields) keeps the label column and takes the full width underneath.
  On a phone the track narrows rather than collapsing - a toggle sizes to
  itself, a free-text field goes full width, and everything else stays beside
  its label.
* **Nested settings** — `.pane-nest` indents a group that only means anything
  under the row above it: the wake details under the wake toggle, the catch-up
  floor under the catch-up switch. Where the relationship is an exception
  rather than a detail, and needs saying rather than just indenting, a
  `.pane-exception` line introduces it (the schedule's include patterns, which
  carve holes in the excludes directly above them). A pair of sibling sections
  of identical shape is the thing this replaces: two pattern lists read as
  unrelated lists when one is an exception to the other.

## Components

Reach for these rather than rebuilding them.

### Structure and navigation

* **Dialogs** — `BaseModal`. Supplies `role="dialog"`, `aria-modal`, Escape,
  the focus trap, the scroll lock and focus restore. Use its `form` prop when a
  footer submit button must submit fields in the body. Never hand-roll an
  overlay.
  * yes/no destructive prompt → `ConfirmDeleteDialog` (`show`, `title`,
    `submitting`, `error`, `confirmLabel`, `submittingLabel`)
  * a form → `ModalFormActions` in the `#footer` slot
* **Tabs** — `BaseTabs` (`tabs`, `v-model`, `label`). Carries the ARIA roles
  and keyboard behaviour; a hand-rolled row of buttons does not. Every tab
  panel is `.tab-content fade-in`.
* **Disclosures** — `BaseDisclosure` (`title`, optional `badge` / `badgeTone`)
  for a labelled section that opens and closes. `flush` makes it a row of a
  card split by hairlines, with a `count` and a one-line `preview` of what is
  inside while closed (a file set's parts). It announces its state and
  rotates its chevron on the shared duration; the badge says what is inside
  without opening it.
* **Ruled rows** — `.flush-rows` holding `.flush-row`s, for a section long
  enough to need folding: each row a `BaseDisclosure` with `flush`, so the
  closed section is a list of titles and one-line previews. `.flush-caption`
  names the rows under it. Inside a settings section the rules run edge to
  edge. A row with its own switch is a `RuntimeRow` (a host's database
  settings), whose fields sit in `.pane-fields`: hints below the control, and
  `.pane-row--half` for two short fields on one line.
* **Folding table rows** — `.data-table--fold` beside `.data-table--stack`, for
  a table whose stacked rows are long on a phone. A row is its `.fold-title`
  cell (`FoldToggle.vue`, the name, a `.fold-preview`) and its `.fold-switch`
  cell; the rest shows once the row has `.fold-open`. A wide screen keeps the
  plain table.
* **Help** — `HelpHint` (`label`, optional `align="end"`), the `?` beside a
  label, a field title, or a pane head, disclosing prose that explains what a
  setting *does* rather than what to type into it - the sentence a reader
  needs once, not on every visit. Click-toggled, one open at a time across the
  page, closes on Escape or an outside click. A unit, a default, a sentinel
  value ("Leave empty to..."), or anything reflecting live state stays a plain
  `.field-hint` instead - the difference is whether the sentence would still
  be true with the field left empty.
* **Documentation links** — `DocsLink` (`topic`), the `?` that opens the
  matching part of `docs/` in a new tab. Every page title has one beside it
  (CI checks this); `DetailHeader` (`docs`, left out for an agent),
  `BaseModal` (`docs`) and a `SettingsRail` section (`docs`) render their own.
  In a panel header, wrap the
  title and the link in `.title-with-docs`, so the link stays out of the
  heading's name. Topics live in `src/utils/docs.ts`, and `docs.test.ts` fails
  when one names a page or heading that does not exist. Give a new page, create
  dialog or settings section a topic wherever the docs describe it.
* **Segmented controls** — `BaseSegmented`, same reasoning.
* **Breadcrumbs** — `.detail-breadcrumb` with `.crumb-link` / `.crumb-sep` /
  `.crumb-current` for a detail view's trail. A *path* trail is `.path-crumbs`
  with `.crumb`, `.crumb-last` on the tail and `.crumb-root` on a `/` root.
* **Sorting** — `SortControls` driven by the `useListSort` composable.

### Content

* **Entity cards** — `.entity-card` is the clickable card in a `.card-grid`,
  with `.entity-card--notable` for a thing switched off but still listed,
  `--hidden` / `--dim` for the two steps back from that, and `--highlighted`
  for the one a link landed on. Inside: `.card-top` / `.card-info` /
  `.card-name` / `.card-meta` / `.card-stats` (`.stat` + `.stat-value` +
  `.stat-label`) / `.card-actions` (`--spread` when a control leads the row).
  `.meta-pill` for a count or classification beside the name. A schedule card
  (the repository's Schedules tab) renders through `ScheduleCard`, which fills
  that shape from a `ScheduleRow`.
* **One card style.** Every card - `.panel`, `.tiles`, `.rows`,
  `.list-group`, a framed table - is the same surface: `--bg-card` fill, a
  1px `--border` line and `--radius` corners. What sits inside a card is split
  by hairlines (`--border` between cells, `--border-subtle` between rows),
  never by another filled or bordered box, and never by the darker
  `--bg-base`. Code and log output is the one inset, on `--bg-code`.
* **Buttons are never centred.** A row of actions sits at the right end
  of what it acts on (Cancel / Save at a form's foot, a row's actions at its
  far right); an empty state, error card or "Load more" is left-aligned with
  its button under it. Two actions that belong together share one
  `margin-left: auto` group instead of each taking an auto margin.
* **Tiles** — `.tiles` is one card split into cells by 1px hairlines (the
  container's border colour shows through a 1px gap), not a row of separate
  boxes; `.tile` is a cell. `--lg` is the dashboard's headline step and
  `--link` marks one that navigates.
* **Stats** — a labelled number is `.stat-label` + `.stat-value`, with
  `.stat-sub` for the line under it saying what the number is of. The two
  larger roles are modifiers: `.stat-value--lg` for a panel tile, `--xl` for a
  dashboard headline. Both lay out as a row, so a badge or status dot beside
  the number needs no extra wrapper.
* **Entity rows** — for lists too long for a card each: `.rows` is the bordered
  container, `.agent-row` one entry, with `.agent-row-stripe` (`--success` /
  `--warning` / `--danger` / `--muted`) down its left edge and
  `.agent-row-name` / `-when` / `-sub` / `-stats` / `-actions` across it.
  `.agent-row-detail` is the expanded body under a row.
* **Group labels** — `.group-label` is the small uppercase caption over a group
  of values, `--lg` where it heads an editable form group, `--warning` /
  `--danger` where it takes the tone of the block it names.
* **Tables** — `.data-table` inside `.table-wrap` (`--framed` when the table is
  itself the card). The wrapper is not optional: without it a wide table
  pushes the whole page sideways on a phone instead of scrolling in its own
  box, and CI rejects a `<table>` that has none. `.data-table--compact` only for wide numeric grids.
  Cell typography is `.cell-ts` / `.cell-date` / `.cell-host` / `.cell-size` /
  `.cell-mono` / `.cell-muted`, plus `.cell-truncate` for a message of
  unbounded length.
* **Badges** — `.badge` with one of `.badge--success|warning|danger|info|`
  `accent|neutral`, chosen through `src/utils/badge.ts`. For live state
  (Online, Running) the badge *contains* a `<span class="badge-dot" />`; the
  class is the dot, not a modifier, and on the badge itself it collapses it to
  a 6.4px circle. Omit the dot for classification (Manual, Admin).
  `.badge--pulse` marks work in flight. `EntityStatusBadges` renders the
  running/notable/issue row on a card.
* **Tags** — `EntityTags` for the editor; `.tag-pill`, `.tag-dropdown` and
  friends for the filter dropdown.
* **Charts** — one `.chart-legend` for every chart (`--stack` beside a bar,
  `.chart-legend-item--toggle` where the legend switches a series off,
  `.chart-legend-swatch--dot` for a status rather than a slice).
  `MetricLineChart` for a labelled line chart,
  `ChartRangeControls` for the repo/range picker in a panel header,
  `.chart-desc` for the caption under the heading. Options come from
  `useChartTheme` and `useBytesLineChartOptions`; data from
  `useRangeFilteredFetch`.
* **Archive browsing** — `ArchiveFileBrowser`, which owns the path, contents,
  index-status polling and download URLs through `useArchiveBrowser`. A caller
  picks the archive and passes `repo-id` and `archive`.
* **Overrides** — `OverrideNote` is the block naming the things that overrule
  the setting above it (the schedules that wake a host whatever its own Power
  pane says): an `.override-lead` sentence, then each entity as its own
  `.override-link` row rather than a run of bare links sharing one wrapped
  line, which on a phone is not a separable target. It renders nothing for an
  empty list, and both the agent and repository Power panes use it.
* **Monospace output** — `.detail-pre`, or `.error-pre` / `.warning-pre` for
  the toned variants. `CardError` for a collapsible error with a toggle.
* **Secrets** — the one-time reveal of a token is `.token-notice` /
  `.token-warning` / `.token-box` / `.token-text`; a repository passphrase is
  the same shape as `.passphrase-*`.
* **Progress** — `.progress-row` > `.progress-track` > `.progress-bar`, with
  `.progress-label` alongside.
* **Borg pattern help** — `BorgPatternReference`, `variant="inline"` under a
  textarea or `variant="sidebar"` beside an editor.

### Forms

* **Durations** — `DurationInput` for every length of time a user edits: a
  number and its unit in one box. The model is a whole number of `base-unit`,
  and `NaN` while what is typed cannot be saved, so check it before saving
  (`EditableSection` takes `invalid`). `zero` names what a stored 0 means
  ("Forever", "Never", "Schedule default"). Never a bare number field with the
  unit in its label. `DurationSetting` is the same control as a system setting
  row with its default.
* **Vocabulary** — `.field` / `.field-label` / `.input`, with `.field-hint` for
  help text and `.form-error` / `.form-success` for messages. Every text-shaped
  control (`input`, `select`, `textarea`) carries `.input`; checkboxes, radios
  and file pickers do not. `.form-group` / `.form-label` / `.form-input` and
  `.msg-error` / `.msg-success` are retired names and are rejected by CI. A
  hint that explains what the setting *does* rather than what to type is a
  `HelpHint` (see Structure and navigation, above), not a permanent
  `.field-hint`.
* **Layout** — `.form-grid` (two columns, `.field-full` to span both) or
  `.form-stack` (one column); `.field-row` for fields side by side, with
  `.field-narrow` for a short value.
* **Inline variants** — `.field field-inline` puts a control beside its label
  instead of under it (used for toggles); `.field-label-row` shares a label's
  row with a secondary control (`--tight` when that control is only a
  `HelpHint`, so the two sit close together rather than spread across the
  field's full width); `.toggle-row` (+ `--spread`) pairs a toggle with
  `.toggle-row-label`.
* **Sizing** — `.input-sm` for a toolbar or table-header control;
  `.select-input` (+ `--sm` / `--md` / `--lg`) for a `<select>` that sizes to
  its content; `.filter-input` for a table column filter; `.area-input`
  (+ `--sm`) for a textarea of paths or patterns.
* **Toggles** — `ToggleSwitch` for a setting that applies on change. A native
  checkbox only inside a multi-select list, or in a form with an explicit Save.
* **Editable cards** — `EditableInfoCard` owns the whole read/edit/Cancel/Save
  shell for a card whose header is just a title. A card that drives its own
  `.info-card-header` (because it carries extra actions there) shares only the
  footer, via `EditFormActions`.
* **Per-agent overrides** — `PerAgentFields`, for a schedule form section
  configured separately per selected agent.

### States

* **Loading** — `BaseSpinner` (`sm` / `md` / `lg`); `.loading-row` to centre
  one in the space the content will take; `BaseSkeleton` for a content
  placeholder. Never hand-roll a bordered spinning circle.
* **Empty** — `EmptyState`, with an action wherever one would resolve the
  emptiness. `.state-msg` is for errors and for `.state-msg--inline` inside a
  dashboard widget — not for "nothing here yet", which CI rejects.
* **Error** — `.error-banner` above the content it invalidates - which is what
  a failed page or panel load is - `.state-msg--inline state-error` for a
  failure inside a widget, and `.form-error` under the control that failed. A
  view that can load must render all three of spinner, error and empty; two of
  them used to leave a failed fetch showing an empty table.
  `ErrorPage` for a full-screen failure (`code`, `tone`, slots for a source
  line and detail).
* **Danger zone** — `.danger-zone` / `.danger-body` / `.danger-info` /
  `.danger-heading` / `.danger-desc` on a detail page's destructive panel.
* **Live activity** — `.pulse-dot` (`--success` / `--accent`) for a breathing
  dot; `.spinning` to turn any icon into a busy indicator.
* **Toasts** — `useToast` and `ToastContainer` for transient outcomes;
  `.save-success` for a confirmation that stays beside a submit button.

## Wording and icons

* **Case** — sentence case for every label, heading, button, dialog title and
  column head; only product and protocol nouns keep their capitals (Borg, SSH,
  SMTP, TOTP, API). Page titles are the exception: they are the names of pages
  and keep their Title Case. CI checks the labels.
* **Verbs** — one action, one verb. Creating something is *New* everywhere:
  the header button, the empty state's action and the dialog it opens. *Import*
  and *Adopt* are for taking something that already exists. A form's own submit
  button still says what it does (*Create schedule*, *Save changes*).
* **Icons** — `@lucide/vue` only, never an HTML entity or a literal glyph.
  Sizes are 12 (inline with small text), 14 (inline and in controls), 16
  (headings), 20 (section headers), 40 (empty states). CI rejects any other
  size.
* **Busy labels** — three periods, `'Saving...'`, never an ellipsis character.
* **Secondary text** — `.muted` for a hint, an unset placeholder or an inactive
  value. `.mono` for machine values inline.

## Adding something new

1. **Is it a variant of something here?** Add a modifier
   (`.thing--variant`) next to the base rule in `style.css`.
2. **Is this its second use?** Move the rule into `style.css`'s
   `@layer components`, delete both copies, and add the class to the `OWNED`
   list in `shared-components.test.ts`.
3. **Is the markup duplicated too?** Extract a component into
   `frontend/src/components/`, with props for what differs and slots for what
   the callers own.
4. **Is it genuinely one-of-a-kind?** A scoped `<style>` block is correct.
   Keep the view under 1,800 lines; split on a tab or dialog boundary before
   raising that number.

New visual constants go in `style.css` as tokens, never inline. New shared
classes belong in `@layer components` so Tailwind's cascade layers keep utility
classes winning over them.
