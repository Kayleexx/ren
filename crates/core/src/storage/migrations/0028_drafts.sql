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
CREATE TABLE edits_kept (
    operation_id TEXT NOT NULL REFERENCES tool_operations (id),
    run_id       TEXT NOT NULL REFERENCES runs (id),
    path         TEXT NOT NULL,
    at           INTEGER NOT NULL,
    old          TEXT NOT NULL,
    new          TEXT NOT NULL,
    before_hash  TEXT,
    after_hash   TEXT NOT NULL,
    first        INTEGER NOT NULL,
    diff         TEXT NOT NULL,
    added        INTEGER NOT NULL,
    removed      INTEGER NOT NULL,
    risk         TEXT,
    for_task     INTEGER NOT NULL DEFAULT 0,
    written      INTEGER,
    state        TEXT NOT NULL DEFAULT 'proposed'
        CHECK (state IN ('proposed', 'writing', 'written', 'undoing', 'undone', 'dropped')),
    draft_id     TEXT,
    moved_from   TEXT,
    PRIMARY KEY (operation_id, path)
) STRICT;
INSERT INTO edits_kept (rowid, operation_id, run_id, path, at, old, new, before_hash, after_hash,
    first, diff, added, removed, risk, for_task, written, state)
SELECT rowid, operation_id, run_id, path, at, old, new, before_hash, after_hash, first, diff,
    added, removed, risk, for_task, written, state FROM edits;
DROP TABLE edits;
ALTER TABLE edits_kept RENAME TO edits;
CREATE INDEX edits_by_run ON edits (run_id, path);
CREATE INDEX edits_by_path ON edits (path, written) WHERE state = 'written';
CREATE INDEX edits_open ON edits (state) WHERE state IN ('writing', 'undoing');
CREATE INDEX edits_by_draft ON edits (draft_id) WHERE draft_id IS NOT NULL;
ALTER TABLE runs ADD COLUMN cut INTEGER NOT NULL DEFAULT 0;
