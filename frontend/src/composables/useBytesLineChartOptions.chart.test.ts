// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Lays the options out in a real chart: Chart.js decides when each scale hook
// runs, so calling the hooks by hand does not show which ticks are drawn.

import { afterEach, describe, expect, it } from 'vitest'
import { defineComponent, h } from 'vue'
import { mount } from '@vue/test-utils'
import { Chart, LineController } from 'chart.js'
import type { ChartOptions } from 'chart.js'
import '../chartSetup'
import { useBytesLineChartOptions } from './useBytesLineChartOptions'

// vue-chartjs registers this when it renders a <Line>.
Chart.register(LineController)

let chart: Chart<'line', number[]> | undefined

afterEach(() => {
  chart?.destroy()
  chart = undefined
})

function lineOptions(): ChartOptions<'line'> {
  let options: ChartOptions<'line'> = {}
  mount(
    defineComponent({
      setup() {
        options = useBytesLineChartOptions().bytesLineOptions(true)
        return () => h('div')
      },
    }),
  )
  return options
}

/** happy-dom has no 2D context; layout only needs one that measures text. */
function canvasWithContext(): HTMLCanvasElement {
  const canvas = document.createElement('canvas')
  const context = new Proxy(
    { canvas, measureText: (text: string) => ({ width: text.length * 6 }) },
    {
      get: (target, key) => (key in target ? Reflect.get(target, key) : (): void => undefined),
    },
  )
  Object.defineProperty(canvas, 'getContext', { value: () => context })
  return canvas
}

function drawnAxis(data: number[]): { min: number; max: number; labels: unknown[] } {
  chart = new Chart(canvasWithContext(), {
    type: 'line',
    data: { labels: data.map((_, i) => String(i)), datasets: [{ label: 'Original', data }] },
    options: { ...lineOptions(), responsive: false, animation: false },
  })
  chart.resize(400, 220)
  const { min, max, ticks } = chart.scales.y!
  return { min, max, labels: ticks.map((t) => t.label) }
}

const TB = 1024 ** 4

describe('useBytesLineChartOptions in a chart', () => {
  it('draws no tick below zero for a series that starts at zero', () => {
    expect(drawnAxis([0, 2.5e12, 9.6e12])).toEqual({
      min: 0,
      max: 10 * TB,
      labels: ['0 B', '2.0 TB', '4.0 TB', '6.0 TB', '8.0 TB', '10.0 TB'],
    })
  })

  it('starts at zero for a series that stays far above it', () => {
    expect(drawnAxis([1.6e12, 1.7e12, 1.9e12])).toEqual({
      min: 0,
      max: 2 * TB,
      labels: ['0 B', '512.0 GB', '1.0 TB', '1.5 TB', '2.0 TB'],
    })
  })

  it('labels the axis of an all-zero series', () => {
    expect(drawnAxis([0, 0])).toEqual({ min: 0, max: 1, labels: ['0 B', '1.0 B'] })
  })
})
