// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// The theme's storage helpers, which it otherwise inlines into every page.
// The page passes the site root as data-md-scope on this script's tag.
;(function () {
  var scope = new URL(document.currentScript.dataset.mdScope, location)
  window.__md_scope = scope
  window.__md_hash = function (value) {
    return Array.from(value).reduce(function (hash, char) {
      return (hash << 5) - hash + char.charCodeAt(0)
    }, 0)
  }
  window.__md_get = function (key, storage, base) {
    storage = storage || localStorage
    base = base || window.__md_scope
    return JSON.parse(storage.getItem(base.pathname + '.' + key))
  }
  window.__md_set = function (key, value, storage, base) {
    storage = storage || localStorage
    base = base || window.__md_scope
    try {
      storage.setItem(base.pathname + '.' + key, JSON.stringify(value))
    } catch (e) {
      // Storage full or disabled: the preference is just not remembered.
    }
  }
})()
