// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Opens the content tab a link's #fragment points at, as the theme's inline
// content script does.
;(function () {
  var target = document.getElementById(location.hash.slice(1))
  if (target && target.name) {
    target.checked = target.name.startsWith('__tabbed_')
  }
})()
