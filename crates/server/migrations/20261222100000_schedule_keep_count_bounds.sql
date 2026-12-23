-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A negative keep count used to be stored as given and then failed config
-- assembly for every agent its schedule targets, so none of them backed up.
-- Only 0 to 1000000 is allowed from now on (MAX_KEEP_COUNT in
-- crates/server/src/api/schedules/retention.rs).
--
-- Existing rows are repaired first, so that no archive is pruned that would
-- have been kept before:
--   * A negative count next to one above zero becomes the maximum, borg's own
--     meaning of -1 ("no limit"). Zero would prune that whole interval as soon
--     as the agent's config assembles again.
--   * With no count above zero, a negative one becomes 0: a schedule keeping
--     nothing skips its prune altogether, while a lone maximum would start one
--     that thins its archives out to that interval.
--   * A count above the maximum becomes the maximum. A million hours is 114
--     years, longer than any archive's age, so it keeps the same archives.
UPDATE schedules
SET keep_hourly = CASE WHEN keep_hourly < 0 THEN unlimited ELSE LEAST(keep_hourly, 1000000) END,
    keep_daily = CASE WHEN keep_daily < 0 THEN unlimited ELSE LEAST(keep_daily, 1000000) END,
    keep_weekly = CASE WHEN keep_weekly < 0 THEN unlimited ELSE LEAST(keep_weekly, 1000000) END,
    keep_monthly = CASE WHEN keep_monthly < 0 THEN unlimited ELSE LEAST(keep_monthly, 1000000) END,
    keep_yearly = CASE WHEN keep_yearly < 0 THEN unlimited ELSE LEAST(keep_yearly, 1000000) END
FROM (
    SELECT id AS repaired_id,
           CASE
               WHEN GREATEST(keep_hourly, keep_daily, keep_weekly, keep_monthly, keep_yearly) > 0
                   THEN 1000000
               ELSE 0
           END AS unlimited
    FROM schedules
    WHERE LEAST(keep_hourly, keep_daily, keep_weekly, keep_monthly, keep_yearly) < 0
       OR GREATEST(keep_hourly, keep_daily, keep_weekly, keep_monthly, keep_yearly) > 1000000
) AS repaired
WHERE schedules.id = repaired_id;

ALTER TABLE schedules
    ADD CONSTRAINT schedules_keep_hourly_range CHECK (keep_hourly BETWEEN 0 AND 1000000),
    ADD CONSTRAINT schedules_keep_daily_range CHECK (keep_daily BETWEEN 0 AND 1000000),
    ADD CONSTRAINT schedules_keep_weekly_range CHECK (keep_weekly BETWEEN 0 AND 1000000),
    ADD CONSTRAINT schedules_keep_monthly_range CHECK (keep_monthly BETWEEN 0 AND 1000000),
    ADD CONSTRAINT schedules_keep_yearly_range CHECK (keep_yearly BETWEEN 0 AND 1000000);
