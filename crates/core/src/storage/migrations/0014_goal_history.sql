ALTER TABLE objectives ADD COLUMN history TEXT NOT NULL DEFAULT '[]';
CREATE INDEX objectives_stopped ON objectives (stop) WHERE stop IS NOT NULL;
