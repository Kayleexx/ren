ALTER TABLE model_invocations ADD COLUMN reserved INTEGER NOT NULL DEFAULT 0;
ALTER TABLE attempts ADD COLUMN ended_at INTEGER;
ALTER TABLE runs ADD COLUMN delivered INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN continues TEXT REFERENCES runs (id);
ALTER TABLE session_messages ADD COLUMN tokens INTEGER;
ALTER TABLE session_messages ADD COLUMN folded INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_messages ADD COLUMN shown TEXT;
ALTER TABLE attempts ADD COLUMN waits TEXT;
ALTER TABLE tool_operations ADD COLUMN folded INTEGER NOT NULL DEFAULT 0;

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
    stop        TEXT CHECK (stop IN ('paused', 'budget', 'stalled', 'deadline', 'unavailable')),
    stop_detail TEXT,
    confirmed   INTEGER NOT NULL DEFAULT 0,
    checks      TEXT,
    revised_at  INTEGER,
    resumed     INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
) STRICT;

CREATE TABLE refusals (
    server   TEXT PRIMARY KEY,
    reason   TEXT NOT NULL,
    asked_ms INTEGER NOT NULL CHECK (asked_ms > 0),
    until    INTEGER NOT NULL
) STRICT;

CREATE TABLE context_blocks_next (
    invocation_id TEXT NOT NULL REFERENCES model_invocations (id),
    position      INTEGER NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('instructions', 'rule', 'tools', 'summary',
                      'conversation', 'note', 'request', 'turn', 'change', 'file', 'objective')),
    source        TEXT NOT NULL,
    revision      INTEGER NOT NULL,
    tokens        INTEGER NOT NULL,
    why           TEXT NOT NULL,
    after_seq     INTEGER,
    PRIMARY KEY (invocation_id, position)
) STRICT;
INSERT INTO context_blocks_next SELECT * FROM context_blocks;
DROP TABLE context_blocks;
ALTER TABLE context_blocks_next RENAME TO context_blocks;

CREATE INDEX tool_operations_by_outcome ON tool_operations
    (task_id, length(outcome_json), substr(outcome_json, 1, 160))
    WHERE status = 'succeeded' AND superseded = 0;
CREATE INDEX tool_operations_dependent ON tool_operations (task_id)
    WHERE tool IN ('recall_memory', 'delegate') AND superseded = 0 AND status = 'succeeded';
CREATE INDEX tool_operations_repeats ON tool_operations
    (task_id, tool, substr(arguments_json, 1, 160)) WHERE superseded = 0;
CREATE INDEX tool_operations_failed ON tool_operations (task_id, invocation_id)
    WHERE status = 'failed';
CREATE INDEX session_messages_sent ON session_messages (session_id, seq)
    WHERE superseded = 0 AND folded < 2;
CREATE INDEX session_messages_folded ON session_messages (run_id, seq)
    WHERE superseded = 0 AND folded = 2 AND shown IS NOT NULL;
CREATE INDEX tool_operations_reads ON tool_operations (task_id)
    WHERE tool = 'read_file' AND status = 'succeeded' AND superseded = 0;
DROP INDEX tool_operations_by_task;
CREATE INDEX tool_operations_by_task ON tool_operations (task_id, call_id);
DROP INDEX model_invocations_by_attempt;
CREATE INDEX model_invocations_by_attempt ON model_invocations (attempt_id, status, reserved);
