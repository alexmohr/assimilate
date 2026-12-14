// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Restores the content tabs last chosen (feature content.tabs.link), as the
// theme's inline script does.
;(function () {
  var tabs = window.__md_get('__tabs')
  if (!Array.isArray(tabs)) return
  document.querySelectorAll('.tabbed-set').forEach(function (set) {
    var labels = Array.from(set.querySelector('.tabbed-labels').getElementsByTagName('label'))
    for (var i = 0; i < tabs.length; i++) {
      var label = labels.find(function (candidate) {
        return candidate.innerText.trim() === tabs[i]
      })
      if (label) {
        document.getElementById(label.htmlFor).checked = true
        return
      }
    }
  })
})()
