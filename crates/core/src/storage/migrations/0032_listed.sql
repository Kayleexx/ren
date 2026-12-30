ALTER TABLE objectives ADD COLUMN listed INTEGER NOT NULL DEFAULT 0;
UPDATE objectives SET listed = 1;
