CREATE TABLE edits (
    operation_id TEXT PRIMARY KEY REFERENCES tool_operations (id),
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
        CHECK (state IN ('proposed', 'writing', 'written', 'undoing', 'undone', 'dropped'))
) STRICT;
CREATE INDEX edits_by_run ON edits (run_id, path);
CREATE INDEX edits_by_path ON edits (path, written) WHERE state = 'written';
CREATE INDEX edits_open ON edits (state) WHERE state IN ('writing', 'undoing');
