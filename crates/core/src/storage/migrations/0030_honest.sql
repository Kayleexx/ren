ALTER TABLE draft_files ADD COLUMN digest TEXT;
ALTER TABLE drafts ADD COLUMN hash TEXT;
UPDATE drafts SET hash = '' WHERE state = 'open';
CREATE TABLE test_named (
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    name         TEXT NOT NULL,
    command      TEXT NOT NULL,
    PRIMARY KEY (workspace_id, name)
) STRICT;
CREATE TABLE seen_files (
    run_id  TEXT NOT NULL REFERENCES runs (id),
    path    TEXT NOT NULL,
    content BLOB,
    PRIMARY KEY (run_id, path)
) STRICT;
CREATE TABLE clashes (
    draft_id TEXT NOT NULL REFERENCES drafts (id) ON DELETE CASCADE,
    run_id   TEXT NOT NULL REFERENCES runs (id),
    path     TEXT NOT NULL,
    content  BLOB,
    PRIMARY KEY (draft_id, run_id, path)
) STRICT;
CREATE TRIGGER seen_files_done AFTER UPDATE OF status ON runs
WHEN new.status IN ('completed', 'failed', 'cancelled')
BEGIN
    DELETE FROM seen_files WHERE run_id = new.id;
END;
DROP INDEX edits_by_draft;
CREATE INDEX edits_by_draft ON edits (draft_id, path) WHERE draft_id IS NOT NULL;
