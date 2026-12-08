-- One row per note, holding its current revision. A NULL agent means shared with the project.
CREATE TABLE memories (
    id           TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    agent_id     TEXT REFERENCES agents (id),
    kind         TEXT NOT NULL CHECK (kind IN ('experience', 'fact', 'method')),
    urgency      TEXT NOT NULL CHECK (urgency IN ('knowledge', 'decision', 'rule')),
    status       TEXT NOT NULL
        CHECK (status IN ('current', 'proposed', 'superseded', 'forgotten')),
    revision     INTEGER NOT NULL,
    content      TEXT NOT NULL,
    normal       TEXT NOT NULL, -- for exact duplicates only, never for similarity
    topics       TEXT NOT NULL,
    author       TEXT NOT NULL CHECK (author IN ('user', 'agent', 'learned')),
    replaces     TEXT REFERENCES memories (id),
    request_id   TEXT UNIQUE,
    updated_at   INTEGER NOT NULL
) STRICT;
CREATE INDEX memories_by_scope ON memories (workspace_id, status, urgency, updated_at);
CREATE INDEX memories_by_text ON memories (workspace_id, normal);

-- Never changed, except that forgetting erases the text.
CREATE TABLE memory_revisions (
    seq         INTEGER PRIMARY KEY,
    memory_id   TEXT NOT NULL REFERENCES memories (id),
    revision    INTEGER NOT NULL,
    agent_id    TEXT REFERENCES agents (id),
    urgency     TEXT NOT NULL,
    content     TEXT NOT NULL,
    topics      TEXT NOT NULL,
    author      TEXT NOT NULL,
    method      TEXT,
    recorded_at INTEGER NOT NULL,
    UNIQUE (memory_id, revision)
) STRICT;

CREATE VIRTUAL TABLE memory_text USING fts5 (content);

CREATE TABLE evidence (
    memory_id   TEXT NOT NULL REFERENCES memories (id),
    revision    INTEGER NOT NULL,
    run_id      TEXT REFERENCES runs (id),
    source      TEXT NOT NULL,
    quote       TEXT,
    observed_at INTEGER NOT NULL
) STRICT;
CREATE INDEX evidence_by_memory ON evidence (memory_id);
CREATE INDEX evidence_by_run ON evidence (run_id);

-- A run whose content was forgotten is never replayed to a model or learned from again.
ALTER TABLE runs ADD COLUMN withheld INTEGER NOT NULL DEFAULT 0;

-- One pending learning job per session: messages after `done_seq` up to `upto_seq`.
CREATE TABLE learn_jobs (
    session_id TEXT PRIMARY KEY REFERENCES sessions (id),
    upto_seq   INTEGER NOT NULL,
    done_seq   INTEGER NOT NULL DEFAULT 0,
    attempts   INTEGER NOT NULL DEFAULT 0,
    error      TEXT
) STRICT;

-- NULL leaves the default: on for a model served on this machine, off otherwise.
ALTER TABLE workspaces ADD COLUMN learning INTEGER;
