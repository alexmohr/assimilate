<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Branding

The Assimilate icon. The drawing itself exists once, as
`frontend/public/icon.svg`; every other file is rendered from it, so change the
drawing there and render the others again.

| File | What it is | Used for |
| --- | --- | --- |
| `../frontend/public/icon.svg` | The head as a line drawing on a transparent background (stroke `black`, width 10, view box `228 100 744 744`) | `frontend/public/icon.png`, `favicon.png`, `docs/assets/icon.png` |
| `app-icon-full.png` | The app icon, full bleed: the same drawing in the view box `107 2 987 987`, which leaves room for a launcher's round or squircle mask, with the line colour `#052e16` on a top-to-bottom gradient from `#166534` to `#03110a` | `frontend/public/icon-192.png`, `icon-512.png`, `apple-touch-icon.png` |
| `app-icon.png` | The app icon with rounded corners (radius 22% of the side) on a transparent background | The README, `desktop/icons/*` |
| `badge.svg` | The head as a solid white shape, for the small status-bar icon of a push notification (only its alpha channel is used) | `frontend/public/badge.png` |

## Not in use

Kept for reference; nothing ships them.

* `original/`: the first icon, the full bust.
* `alternates/`: the app icon on a plain background instead of the gradient,
  with the line in the background colour: `white` (`#ffffff`, black line),
  `night` (`#111827`), `slate` (`#1f2937`) and `forest` (`#14532d`).
