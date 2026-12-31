-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The places machines stand in, named by an admin. A machine without one is
-- somewhere the server does not know. A copy counts as offsite when its
-- machine is in another location than the host it holds a backup of.
CREATE TABLE locations (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL CHECK (name <> ''),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- "Office" and "office" are one place.
CREATE UNIQUE INDEX locations_name_key ON locations (LOWER(name));

-- A location a machine is in cannot be deleted. NO ACTION rather than RESTRICT,
-- which newer PostgreSQL versions report under another error code.
ALTER TABLE machines
    ADD COLUMN location_id BIGINT REFERENCES locations (id);

CREATE INDEX idx_machines_location_id ON machines (location_id);
