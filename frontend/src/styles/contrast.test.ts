// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'

type RGB = [number, number, number]

interface ColorPair {
  name: string
  foreground: RGB
  background: RGB
}

function relativeLuminance(r: number, g: number, b: number): number {
  const linearize = (c: number): number => {
    const sRGB = c / 255
    return sRGB <= 0.04045 ? sRGB / 12.92 : Math.pow((sRGB + 0.055) / 1.055, 2.4)
  }
  return 0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

function contrastRatio(color1: RGB, color2: RGB): number {
  const l1 = relativeLuminance(...color1)
  const l2 = relativeLuminance(...color2)
  const lighter = Math.max(l1, l2)
  const darker = Math.min(l1, l2)
  return (lighter + 0.05) / (darker + 0.05)
}

function hex(h: string): RGB {
  const clean = h.replace('#', '')
  return [
    parseInt(clean.slice(0, 2), 16),
    parseInt(clean.slice(2, 4), 16),
    parseInt(clean.slice(4, 6), 16),
  ]
}

// Color tokens extracted from frontend/src/style.css :root (light theme)
const light = {
  bgBase: hex('#ffffff'),
  bgCard: hex('#f8fafc'),
  bgSidebar: hex('#f1f5f9'),
  bgInput: hex('#ffffff'),
  bgHover: hex('#f1f5f9'),
  bgElevated: hex('#ffffff'),
  textPrimary: hex('#0f172a'),
  textSecondary: hex('#475569'),
  textMuted: hex('#94a3b8'),
  accent: hex('#1d4ed8'),
  textOnAccent: hex('#ffffff'),
  danger: hex('#dc2626'),
  success: hex('#16a34a'),
  warning: hex('#d97706'),
  info: hex('#0ea5e9'),
  violet: hex('#7c3aed'),
  syntaxComment: hex('#64748b'),
  syntaxKeyword: hex('#7c3aed'),
  syntaxString: hex('#15803d'),
  syntaxVariable: hex('#0369a1'),
  syntaxOperator: hex('#b45309'),
}

// Color tokens extracted from frontend/src/style.css .dark (dark theme)
const dark = {
  bgBase: hex('#111113'),
  bgCard: hex('#18181b'),
  bgSidebar: hex('#131315'),
  bgInput: hex('#111113'),
  bgHover: hex('#202023'),
  bgElevated: hex('#1c1c1f'),
  textPrimary: hex('#f0f0f2'),
  textSecondary: hex('#b4b4bc'),
  textMuted: hex('#76767e'),
  accent: hex('#3b82f6'),
  textOnAccent: hex('#ffffff'),
  danger: hex('#f87171'),
  success: hex('#4ade80'),
  warning: hex('#fbbf24'),
  info: hex('#38bdf8'),
  violet: hex('#a78bfa'),
  syntaxComment: hex('#9494a0'),
  syntaxKeyword: hex('#a78bfa'),
  syntaxString: hex('#86efac'),
  syntaxVariable: hex('#7dd3fc'),
  syntaxOperator: hex('#fcd34d'),
}

// Color tokens extracted from frontend/src/style.css .dark.theme-charcoal and
// .dark.theme-warm. Both inherit the plain dark theme's text, status and syntax
// colours and override the surfaces, the muted text and the accent.
const lighterDark = {
  charcoal: {
    bgBase: hex('#1c1c20'),
    bgCard: hex('#26262b'),
    bgSidebar: hex('#202024'),
    bgInput: hex('#1c1c20'),
    bgHover: hex('#2f2f35'),
    bgElevated: hex('#2d2d33'),
    textMuted: hex('#9a9aa4'),
  },
  warm: {
    bgBase: hex('#1a1917'),
    bgCard: hex('#242321'),
    bgSidebar: hex('#1d1c1a'),
    bgInput: hex('#1a1917'),
    bgHover: hex('#2c2b28'),
    bgElevated: hex('#2a2926'),
    textMuted: hex('#98968f'),
  },
}
const lighterDarkAccent = hex('#5b9af8')
const lighterDarkTextOnAccent = hex('#0b1220')

function lighterDarkPairs(name: 'charcoal' | 'warm'): ColorPair[] {
  const t = lighterDark[name]
  const surfaces = [
    ['base', t.bgBase],
    ['card', t.bgCard],
    ['sidebar', t.bgSidebar],
    ['input', t.bgInput],
    ['hover', t.bgHover],
    ['elevated', t.bgElevated],
  ] as const
  const foregrounds = [
    ['primary text', dark.textPrimary],
    ['secondary text', dark.textSecondary],
    ['muted text', t.textMuted],
    ['accent', lighterDarkAccent],
    ['danger', dark.danger],
    ['success', dark.success],
    ['violet', dark.violet],
  ] as const
  return [
    ...surfaces.flatMap(([surface, background]) =>
      foregrounds.map(([fg, foreground]) => ({
        name: `${name}: ${fg} on ${surface}`,
        foreground,
        background,
      })),
    ),
    {
      name: `${name}: text-on-accent on accent bg`,
      foreground: lighterDarkTextOnAccent,
      background: lighterDarkAccent,
    },
  ]
}

// Color tokens extracted from frontend/src/style.css .dark.theme-borg-dark. It
// inherits the plain dark theme's danger and violet and sets its own surfaces,
// text, accent and success.
const borgDark = {
  bgBase: hex('#0a100d'),
  bgCard: hex('#111a15'),
  bgSidebar: hex('#0c140f'),
  bgInput: hex('#0a100d'),
  bgHover: hex('#17221c'),
  bgElevated: hex('#15201a'),
  textPrimary: hex('#ecf3ee'),
  textSecondary: hex('#a9b8ae'),
  textMuted: hex('#7f9187'),
  accent: hex('#22c55e'),
  textOnAccent: hex('#04130a'),
  success: hex('#a3e635'),
}

// Color tokens extracted from frontend/src/style.css .theme-borg-light. It
// inherits the light theme's base, input and elevated surfaces, danger and
// violet, and sets its own tinted surfaces, text, accent and success.
const borgLight = {
  bgCard: hex('#f7faf8'),
  bgSidebar: hex('#eef4f0'),
  bgHover: hex('#eef4f0'),
  textPrimary: hex('#0d1f15'),
  textSecondary: hex('#46584d'),
  accent: hex('#15803d'),
  success: hex('#4d7c0f'),
}

function pairsOver(
  theme: string,
  surfaces: readonly (readonly [string, RGB])[],
  foregrounds: readonly (readonly [string, RGB])[],
): ColorPair[] {
  return surfaces.flatMap(([surface, background]) =>
    foregrounds.map(([fg, foreground]) => ({
      name: `${theme}: ${fg} on ${surface}`,
      foreground,
      background,
    })),
  )
}

const borgDarkPairs: ColorPair[] = [
  ...pairsOver(
    'borg dark',
    [
      ['base', borgDark.bgBase],
      ['card', borgDark.bgCard],
      ['sidebar', borgDark.bgSidebar],
      ['input', borgDark.bgInput],
      ['hover', borgDark.bgHover],
      ['elevated', borgDark.bgElevated],
    ],
    [
      ['primary text', borgDark.textPrimary],
      ['secondary text', borgDark.textSecondary],
      ['muted text', borgDark.textMuted],
      ['accent', borgDark.accent],
      ['danger', dark.danger],
      ['success', borgDark.success],
      ['violet', dark.violet],
    ],
  ),
  {
    name: 'borg dark: text-on-accent on accent bg',
    foreground: borgDark.textOnAccent,
    background: borgDark.accent,
  },
]

const borgLightPairs: ColorPair[] = [
  ...pairsOver(
    'borg light',
    [
      ['base', light.bgBase],
      ['card', borgLight.bgCard],
      ['sidebar', borgLight.bgSidebar],
      ['hover', borgLight.bgHover],
    ],
    [
      ['primary text', borgLight.textPrimary],
      ['secondary text', borgLight.textSecondary],
    ],
  ),
  ...pairsOver(
    'borg light',
    [
      ['base', light.bgBase],
      ['card', borgLight.bgCard],
    ],
    [
      ['accent', borgLight.accent],
      ['success', borgLight.success],
      ['danger', light.danger],
      ['violet', light.violet],
    ],
  ),
  {
    name: 'borg light: text-on-accent on accent bg',
    foreground: light.textOnAccent,
    background: borgLight.accent,
  },
]

const WCAG_AA = 4.5

const lightPairs: ColorPair[] = [
  { name: 'light: primary text on base', foreground: light.textPrimary, background: light.bgBase },
  { name: 'light: primary text on card', foreground: light.textPrimary, background: light.bgCard },
  {
    name: 'light: primary text on sidebar',
    foreground: light.textPrimary,
    background: light.bgSidebar,
  },
  {
    name: 'light: primary text on elevated',
    foreground: light.textPrimary,
    background: light.bgElevated,
  },
  {
    name: 'light: secondary text on base',
    foreground: light.textSecondary,
    background: light.bgBase,
  },
  {
    name: 'light: secondary text on card',
    foreground: light.textSecondary,
    background: light.bgCard,
  },
  {
    name: 'light: secondary text on sidebar',
    foreground: light.textSecondary,
    background: light.bgSidebar,
  },
  {
    name: 'light: text-on-accent on accent bg',
    foreground: light.textOnAccent,
    background: light.accent,
  },
  {
    name: 'light: text-on-accent on danger bg',
    foreground: light.textOnAccent,
    background: light.danger,
  },
  { name: 'light: accent on base', foreground: light.accent, background: light.bgBase },
  { name: 'light: accent on card', foreground: light.accent, background: light.bgCard },
  { name: 'light: danger on base', foreground: light.danger, background: light.bgBase },
  { name: 'light: violet on base', foreground: light.violet, background: light.bgBase },
  { name: 'light: violet on card', foreground: light.violet, background: light.bgCard },
  {
    name: 'light: primary text on input',
    foreground: light.textPrimary,
    background: light.bgInput,
  },
  {
    name: 'light: primary text on hover',
    foreground: light.textPrimary,
    background: light.bgHover,
  },
]

const syntaxLightPairs: ColorPair[] = [
  {
    name: 'light: syntax comment on input',
    foreground: light.syntaxComment,
    background: light.bgInput,
  },
  {
    name: 'light: syntax keyword on input',
    foreground: light.syntaxKeyword,
    background: light.bgInput,
  },
  {
    name: 'light: syntax string on input',
    foreground: light.syntaxString,
    background: light.bgInput,
  },
  {
    name: 'light: syntax variable on input',
    foreground: light.syntaxVariable,
    background: light.bgInput,
  },
  {
    name: 'light: syntax operator on input',
    foreground: light.syntaxOperator,
    background: light.bgInput,
  },
]

const syntaxDarkPairs: ColorPair[] = [
  {
    name: 'dark: syntax comment on input',
    foreground: dark.syntaxComment,
    background: dark.bgInput,
  },
  {
    name: 'dark: syntax keyword on input',
    foreground: dark.syntaxKeyword,
    background: dark.bgInput,
  },
  { name: 'dark: syntax string on input', foreground: dark.syntaxString, background: dark.bgInput },
  {
    name: 'dark: syntax variable on input',
    foreground: dark.syntaxVariable,
    background: dark.bgInput,
  },
  {
    name: 'dark: syntax operator on input',
    foreground: dark.syntaxOperator,
    background: dark.bgInput,
  },
]

const darkPairs: ColorPair[] = [
  { name: 'dark: primary text on base', foreground: dark.textPrimary, background: dark.bgBase },
  { name: 'dark: primary text on card', foreground: dark.textPrimary, background: dark.bgCard },
  {
    name: 'dark: primary text on sidebar',
    foreground: dark.textPrimary,
    background: dark.bgSidebar,
  },
  {
    name: 'dark: primary text on elevated',
    foreground: dark.textPrimary,
    background: dark.bgElevated,
  },
  {
    name: 'dark: secondary text on base',
    foreground: dark.textSecondary,
    background: dark.bgBase,
  },
  {
    name: 'dark: secondary text on card',
    foreground: dark.textSecondary,
    background: dark.bgCard,
  },
  {
    name: 'dark: secondary text on sidebar',
    foreground: dark.textSecondary,
    background: dark.bgSidebar,
  },
  { name: 'dark: accent on base', foreground: dark.accent, background: dark.bgBase },
  { name: 'dark: accent on card', foreground: dark.accent, background: dark.bgCard },
  { name: 'dark: danger on base', foreground: dark.danger, background: dark.bgBase },
  { name: 'dark: violet on base', foreground: dark.violet, background: dark.bgBase },
  { name: 'dark: violet on card', foreground: dark.violet, background: dark.bgCard },
  { name: 'dark: success on base', foreground: dark.success, background: dark.bgBase },
  { name: 'dark: primary text on input', foreground: dark.textPrimary, background: dark.bgInput },
  { name: 'dark: primary text on hover', foreground: dark.textPrimary, background: dark.bgHover },
]

const knownViolations: ColorPair[] = [
  {
    name: 'VIOLATION light: success (#16a34a) on base (#ffffff) — ~3.3:1, fix: darken --success to #15803d',
    foreground: light.success,
    background: light.bgBase,
  },
  {
    name: 'VIOLATION dark: white text on accent (#3b82f6) — ~3.7:1, fix: darken --accent or use dark text',
    foreground: dark.textOnAccent,
    background: dark.accent,
  },
  {
    name: 'VIOLATION dark: white text on danger (#f87171) — ~2.8:1, fix: darken --danger or use dark text',
    foreground: dark.textOnAccent,
    background: dark.danger,
  },
]

describe('contrastRatio utility', () => {
  it('returns 21:1 for black on white', () => {
    const ratio = contrastRatio([0, 0, 0], [255, 255, 255])
    expect(ratio).toBeCloseTo(21, 0)
  })

  it('returns 1:1 for same color', () => {
    const ratio = contrastRatio([128, 64, 200], [128, 64, 200])
    expect(ratio).toBeCloseTo(1, 5)
  })

  it('is symmetric', () => {
    const a: RGB = [30, 30, 30]
    const b: RGB = [200, 200, 200]
    expect(contrastRatio(a, b)).toBeCloseTo(contrastRatio(b, a), 10)
  })
})

describe('WCAG AA contrast >= 4.5:1 — light theme', () => {
  for (const pair of [...lightPairs, ...syntaxLightPairs]) {
    it(pair.name, () => {
      const ratio = contrastRatio(pair.foreground, pair.background)
      expect(
        ratio,
        `${pair.name}: ratio ${ratio.toFixed(2)}:1 < required ${WCAG_AA}:1`,
      ).toBeGreaterThanOrEqual(WCAG_AA)
    })
  }
})

describe('WCAG AA contrast >= 4.5:1 — dark theme', () => {
  for (const pair of [...darkPairs, ...syntaxDarkPairs]) {
    it(pair.name, () => {
      const ratio = contrastRatio(pair.foreground, pair.background)
      expect(
        ratio,
        `${pair.name}: ratio ${ratio.toFixed(2)}:1 < required ${WCAG_AA}:1`,
      ).toBeGreaterThanOrEqual(WCAG_AA)
    })
  }
})

for (const name of ['charcoal', 'warm'] as const) {
  describe(`WCAG AA contrast >= 4.5:1 — ${name} theme`, () => {
    for (const pair of lighterDarkPairs(name)) {
      it(pair.name, () => {
        const ratio = contrastRatio(pair.foreground, pair.background)
        expect(
          ratio,
          `${pair.name}: ratio ${ratio.toFixed(2)}:1 < required ${WCAG_AA}:1`,
        ).toBeGreaterThanOrEqual(WCAG_AA)
      })
    }
  })
}

for (const [name, pairs] of [
  ['borg dark', borgDarkPairs],
  ['borg light', borgLightPairs],
] as const) {
  describe(`WCAG AA contrast >= 4.5:1 — ${name} theme`, () => {
    for (const pair of pairs) {
      it(pair.name, () => {
        const ratio = contrastRatio(pair.foreground, pair.background)
        expect(
          ratio,
          `${pair.name}: ratio ${ratio.toFixed(2)}:1 < required ${WCAG_AA}:1`,
        ).toBeGreaterThanOrEqual(WCAG_AA)
      })
    }
  })
}

describe('known WCAG AA violations — tracked bugs, fix --success and dark --accent/--danger', () => {
  for (const pair of knownViolations) {
    it.fails(pair.name, () => {
      const ratio = contrastRatio(pair.foreground, pair.background)
      expect(
        ratio,
        `${pair.name}: ratio ${ratio.toFixed(2)}:1 < required ${WCAG_AA}:1`,
      ).toBeGreaterThanOrEqual(WCAG_AA)
    })
  }
})
