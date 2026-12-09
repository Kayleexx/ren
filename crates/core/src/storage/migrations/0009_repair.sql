ALTER TABLE tool_operations ADD COLUMN superseded INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tool_operations ADD COLUMN reads TEXT;
DROP INDEX tool_operations_by_call;
CREATE UNIQUE INDEX tool_operations_by_call ON tool_operations (invocation_id, call_id)
    WHERE superseded = 0;

ALTER TABLE runs ADD COLUMN recalled TEXT;

CREATE TABLE repairs (
    id            INTEGER PRIMARY KEY,
    run_id        TEXT NOT NULL REFERENCES runs (id),
    generation    INTEGER NOT NULL,
    reason        TEXT NOT NULL,
    from_start    INTEGER NOT NULL,
    changed       TEXT NOT NULL,
    kept_calls    INTEGER NOT NULL,
    kept_tokens   INTEGER NOT NULL,
    dropped_calls INTEGER NOT NULL,
    dropped_tokens INTEGER NOT NULL,
    recorded_at   INTEGER NOT NULL
) STRICT;
CREATE INDEX repairs_by_run ON repairs (run_id, id);

CREATE TABLE repair_steps (
    repair_id INTEGER NOT NULL REFERENCES repairs (id),
    position  INTEGER NOT NULL,
    kind      TEXT NOT NULL CHECK (kind IN ('model', 'tool', 'helper')),
    label     TEXT NOT NULL,
    action    TEXT NOT NULL CHECK (action IN ('kept', 'redone', 'dropped')),
    PRIMARY KEY (repair_id, position)
) STRICT;
