ALTER TABLE draft_files ADD COLUMN digest TEXT;
ALTER TABLE drafts ADD COLUMN hash TEXT;
UPDATE drafts SET hash = '' WHERE state = 'open';
