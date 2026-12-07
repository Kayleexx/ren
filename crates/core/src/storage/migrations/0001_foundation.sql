CREATE TABLE workspaces (
    id         TEXT PRIMARY KEY,
    root       TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE agents (
    id           TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    name         TEXT NOT NULL COLLATE NOCASE,
    status       TEXT NOT NULL
        CHECK (status IN ('created', 'ready', 'active', 'resting', 'disabled')),
    created_at   INTEGER NOT NULL,
    UNIQUE (workspace_id, name)
) STRICT;

CREATE TABLE agent_config_versions (
    agent_id    TEXT NOT NULL REFERENCES agents (id),
    version     INTEGER NOT NULL,
    purpose     TEXT NOT NULL,
    config_json TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (agent_id, version)
) STRICT;

CREATE TABLE sessions (
    id         TEXT PRIMARY KEY,
    agent_id   TEXT NOT NULL REFERENCES agents (id),
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE runs (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions (id),
    request_id TEXT NOT NULL UNIQUE,
    status     TEXT NOT NULL
        CHECK (status IN ('queued', 'running', 'waiting', 'completed', 'failed', 'cancelled')),
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE session_messages (
    session_id TEXT NOT NULL REFERENCES sessions (id),
    seq        INTEGER NOT NULL,
    run_id     TEXT NOT NULL REFERENCES runs (id),
    role       TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
    content    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, seq)
) STRICT;

CREATE TABLE tasks (
    id            TEXT PRIMARY KEY,
    run_id        TEXT NOT NULL REFERENCES runs (id),
    status        TEXT NOT NULL
        CHECK (status IN ('pending', 'ready', 'running', 'waiting',
                          'completed', 'failed', 'cancelled', 'superseded')),
    wait_reason   TEXT
        CHECK (wait_reason IN ('input', 'permission', 'resources', 'dependency')),
    claimed_by    TEXT,
    lease_until   INTEGER,
    fencing_token INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    CHECK ((status = 'waiting') = (wait_reason IS NOT NULL))
) STRICT;

CREATE INDEX tasks_by_status ON tasks (status, lease_until);

CREATE TABLE attempts (
    id            TEXT PRIMARY KEY,
    task_id       TEXT NOT NULL REFERENCES tasks (id),
    fencing_token INTEGER NOT NULL,
    status        TEXT NOT NULL
        CHECK (status IN ('running', 'succeeded', 'failed', 'cancelled', 'abandoned', 'stale')),
    started_at    INTEGER NOT NULL,
    UNIQUE (task_id, fencing_token)
) STRICT;

CREATE TABLE model_invocations (
    id            TEXT PRIMARY KEY,
    attempt_id    TEXT NOT NULL REFERENCES attempts (id),
    status        TEXT NOT NULL
        CHECK (status IN ('intent', 'completed', 'failed', 'interrupted')),
    request_json  TEXT NOT NULL,
    response_json TEXT,
    created_at    INTEGER NOT NULL,
    CHECK ((status = 'completed') = (response_json IS NOT NULL))
) STRICT;

CREATE TABLE tool_operations (
    id             TEXT PRIMARY KEY,
    task_id        TEXT NOT NULL REFERENCES tasks (id),
    tool           TEXT NOT NULL,
    arguments_json TEXT NOT NULL,
    status         TEXT NOT NULL
        CHECK (status IN ('intent', 'succeeded', 'failed', 'needs_resolution')),
    outcome_json   TEXT,
    created_at     INTEGER NOT NULL
) STRICT;

CREATE TABLE mailbox_messages (
    id          TEXT PRIMARY KEY,
    agent_id    TEXT NOT NULL REFERENCES agents (id),
    body_json   TEXT NOT NULL,
    enqueued_at INTEGER NOT NULL,
    consumed_at INTEGER
) STRICT;

CREATE INDEX mailbox_pending ON mailbox_messages (agent_id, enqueued_at)
    WHERE consumed_at IS NULL;

-- AUTOINCREMENT: a cursor is never reused, even after retention deletes the newest events.
CREATE TABLE events (
    cursor      INTEGER PRIMARY KEY AUTOINCREMENT,
    id          TEXT NOT NULL UNIQUE,
    recorded_at INTEGER NOT NULL,
    kind_json   TEXT NOT NULL
) STRICT;
