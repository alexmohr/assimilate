<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Branding

The sources of the Assimilate icon. The files the app, the desktop app and the
documentation ship are rendered from these; edit a source here and render it
again instead of editing a rendered file.

| File | What it is | Rendered to |
| --- | --- | --- |
| `app-icon.svg` | The app icon: white head on a green gradient, full bleed, with room for a launcher's round or squircle mask | `frontend/public/icon-192.png`, `icon-512.png`, `apple-touch-icon.png` |
| `app-icon-rounded.svg` | The same with rounded corners on a transparent background | `app-icon.png` (the README), `desktop/icons/*` |
| `logo.svg` | The head as a line drawing on a transparent background | `frontend/public/icon.svg`, `icon.png`, `favicon.png`, `docs/assets/icon.png` |
| `badge.svg` | The head as a solid white shape, for the small status-bar icon of a push notification (only its alpha channel is used) | `frontend/public/badge.png` |

## Not in use

Kept for reference; nothing ships them.

* `original/`: the first icon, the full bust.
* `alternates/`: the app icon on other backgrounds (`white`, `night`, `slate`,
  `forest`).
