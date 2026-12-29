ALTER TABLE draft_files ADD COLUMN digest TEXT;
ALTER TABLE drafts ADD COLUMN hash TEXT;
UPDATE drafts SET hash = '' WHERE state = 'open';
CREATE TABLE test_named (
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    name         TEXT NOT NULL,
    command      TEXT NOT NULL,
    PRIMARY KEY (workspace_id, name)
) STRICT;
