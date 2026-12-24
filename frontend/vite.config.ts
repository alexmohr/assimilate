// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'
import istanbul from 'vite-plugin-istanbul'
import { VITE_LICENSES_FILE, thirdPartyLicenses } from './vite.licenses'

const withCoverage = process.env.VITE_COVERAGE === 'true'

export default defineConfig({
  plugins: [
    vue(),
    tailwindcss(),
    thirdPartyLicenses(fileURLToPath(new URL('node_modules', import.meta.url))),
    ...(withCoverage
      ? [
          istanbul({
            include: ['src/**/*'],
            exclude: ['node_modules', '**/*.spec.ts', '**/*.test.ts'],
            forceBuildInstrument: true,
          }),
        ]
      : []),
  ],
  build: {
    // Every npm package in the bundle, which thirdPartyLicenses turns into
    // third-party-licenses.txt.
    license: { fileName: VITE_LICENSES_FILE },
    sourcemap: withCoverage ? 'inline' : false,
    rolldownOptions: {
      // api-docs.html is the API reference the server answers at /api/docs,
      // built here so its viewer ships with the app instead of from a CDN.
      input: {
        main: fileURLToPath(new URL('index.html', import.meta.url)),
        'api-docs': fileURLToPath(new URL('api-docs.html', import.meta.url)),
      },
    },
  },
  server: {
    proxy: {
      '/api': 'http://localhost:8080',
      '/ws': { target: 'ws://localhost:8080', ws: true },
    },
  },
  test: {
    environment: 'happy-dom',
    setupFiles: ['src/test-utils/setup.ts'],
    include: ['src/**/*.{test,spec}.{ts,tsx}'],
    coverage: {
      provider: 'v8',
      reporter: ['lcov', 'text'],
      reportsDirectory: 'coverage',
    },
  },
})
