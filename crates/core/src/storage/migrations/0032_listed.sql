ALTER TABLE objectives ADD COLUMN listed INTEGER NOT NULL DEFAULT 0;
UPDATE objectives SET listed = 1;
ALTER TABLE objectives ADD COLUMN missing TEXT;
ALTER TABLE objectives ADD COLUMN recovery TEXT;
