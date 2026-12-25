-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A configuration import used to store a negative rate limit as given, which
-- then failed config assembly for every agent its schedule targets, so none of
-- them backed up. Existing rows are repaired to "no limit", since a negative
-- value never limited anything.
UPDATE schedules SET rate_limit_kbps = NULL WHERE rate_limit_kbps < 0;

ALTER TABLE schedules
    ADD CONSTRAINT schedules_rate_limit_kbps_range CHECK (rate_limit_kbps >= 0);
