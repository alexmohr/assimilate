// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Sets the dark class before the app's first paint, so a dark theme does not
// flash light. A blocking classic script in <head>, served from this origin
// rather than inlined, so the page runs under the server's CSP
// (script-src 'self').
;(function () {
  var t = localStorage.getItem('theme')
  if (t === 'dark' || (!t && window.matchMedia('(prefers-color-scheme: dark)').matches)) {
    document.documentElement.classList.add('dark')
  }
})()
