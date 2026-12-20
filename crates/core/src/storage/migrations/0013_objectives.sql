ALTER TABLE model_invocations ADD COLUMN reserved INTEGER NOT NULL DEFAULT 0;
ALTER TABLE attempts ADD COLUMN ended_at INTEGER;

CREATE TABLE objectives (
    run_id      TEXT PRIMARY KEY REFERENCES runs (id),
    revision    INTEGER NOT NULL DEFAULT 1,
    goal        TEXT NOT NULL,
    tokens      INTEGER NOT NULL CHECK (tokens > 0),
    calls       INTEGER CHECK (calls > 0),
    active_ms   INTEGER NOT NULL CHECK (active_ms > 0),
    deadline_at INTEGER,
    helpers     INTEGER NOT NULL CHECK (helpers > 0),
    review      INTEGER NOT NULL DEFAULT 0,
    stop        TEXT CHECK (stop IN ('paused', 'budget', 'stalled', 'deadline')),
    confirmed   INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
) STRICT;
