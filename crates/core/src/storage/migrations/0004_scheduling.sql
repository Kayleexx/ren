-- Delegated work has its own session, so it never becomes an agent's conversation.
ALTER TABLE sessions ADD COLUMN delegated INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN parent_run TEXT REFERENCES runs (id);
ALTER TABLE runs ADD COLUMN parent_operation TEXT REFERENCES tool_operations (id);
CREATE INDEX runs_by_parent ON runs (parent_run) WHERE parent_run IS NOT NULL;
CREATE INDEX runs_waiting ON runs (session_id) WHERE status = 'waiting';

-- Declared by the tool when the intent is recorded; decides what may be replayed.
ALTER TABLE tool_operations ADD COLUMN effect TEXT NOT NULL DEFAULT 'read_only'
    CHECK (effect IN ('pure', 'read_only', 'internal', 'external'));

CREATE TABLE grants (
    agent_id   TEXT NOT NULL REFERENCES agents (id),
    tool       TEXT NOT NULL,
    permission TEXT NOT NULL CHECK (permission IN ('allow', 'ask', 'deny')),
    PRIMARY KEY (agent_id, tool)
) STRICT;

-- A question only the user can answer. Resolved once.
CREATE TABLE approvals (
    operation_id TEXT PRIMARY KEY REFERENCES tool_operations (id),
    run_id       TEXT NOT NULL REFERENCES runs (id),
    kind         TEXT NOT NULL CHECK (kind IN ('permission', 'outcome')),
    status       TEXT NOT NULL CHECK (status IN ('pending', 'allowed', 'denied', 'resolved', 'cancelled')),
    created_at   INTEGER NOT NULL
) STRICT;
CREATE INDEX approvals_pending ON approvals (run_id) WHERE status = 'pending';

-- Versions of inputs that can change under a running task, and what each task relied on.
CREATE TABLE revisions (
    key      TEXT PRIMARY KEY,
    revision INTEGER NOT NULL
) STRICT;

CREATE TABLE run_dependencies (
    run_id   TEXT NOT NULL REFERENCES runs (id),
    key      TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (run_id, key)
) STRICT;
CREATE INDEX run_dependencies_by_key ON run_dependencies (key);
