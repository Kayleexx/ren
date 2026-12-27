CREATE TABLE drafts (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions (id),
    root       TEXT NOT NULL,
    held       INTEGER NOT NULL DEFAULT 0,
    state      TEXT NOT NULL DEFAULT 'open'
        CHECK (state IN ('open', 'applying', 'applied', 'undoing', 'undone', 'discarded'))
) STRICT;
CREATE UNIQUE INDEX drafts_open ON drafts (session_id) WHERE state = 'open';
CREATE INDEX drafts_unfinished ON drafts (state) WHERE state IN ('applying', 'undoing');
CREATE TABLE draft_files (
    draft_id TEXT NOT NULL REFERENCES drafts (id) ON DELETE CASCADE,
    path     TEXT NOT NULL,
    base     BLOB,
    content  BLOB,
    risk     TEXT,
    was      BLOB,
    put      BLOB,
    step     TEXT CHECK (step IN ('pending', 'done', 'left')),
    PRIMARY KEY (draft_id, path)
) STRICT;
CREATE TABLE draft_runs (
    run_id   TEXT PRIMARY KEY,
    draft_id TEXT NOT NULL REFERENCES drafts (id) ON DELETE CASCADE
) STRICT;
CREATE INDEX draft_runs_by_draft ON draft_runs (draft_id);
ALTER TABLE edits ADD COLUMN draft_id TEXT;
ALTER TABLE edits ADD COLUMN moved_from TEXT;
CREATE INDEX edits_by_draft ON edits (draft_id) WHERE draft_id IS NOT NULL;
