-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A failed webhook or web push delivery used to be recorded with the full URL
-- it went to, as the HTTP client's " for url (https://...)". Such a URL is a
-- credential, so take it out of the rows recorded before. The URL is written
-- without spaces, but may contain a closing parenthesis of its own: the greedy
-- match runs to the last one before the next space.
UPDATE notification_deliveries
SET error_message = regexp_replace(error_message, ' for url \(\S*\)', '', 'g')
WHERE error_message LIKE '% for url (%';
