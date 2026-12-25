-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- Native channels for messaging services, next to email, webhook and web push.
ALTER TABLE notification_channels
    DROP CONSTRAINT notification_channels_channel_type_check;
ALTER TABLE notification_channels
    ADD CONSTRAINT notification_channels_channel_type_check CHECK (channel_type IN (
        'email', 'webhook', 'web_push',
        'ntfy', 'gotify', 'telegram', 'pushover', 'slack', 'discord'
    ));

-- The one secret each of them signs in with: an access token, or the whole
-- webhook URL for Slack and Discord. AES-256-GCM encrypted (nonce || ciphertext)
-- under the same key as smtp_password_encrypted. NULL when none is stored, which
-- only an ntfy channel allows.
ALTER TABLE notification_channels ADD COLUMN secret_encrypted BYTEA;
