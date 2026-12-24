CREATE TABLE dismissed (
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    digest       BLOB NOT NULL,
    at           INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, digest)
) STRICT;

CREATE TABLE upkeep (name TEXT PRIMARY KEY) STRICT;
INSERT INTO upkeep (name) VALUES ('review-untrusted');

ALTER TABLE memories ADD COLUMN stale INTEGER NOT NULL DEFAULT 0;

CREATE TABLE note_sources (
    memory_id TEXT NOT NULL REFERENCES memories (id),
    arguments TEXT NOT NULL,
    quote     TEXT NOT NULL,
    PRIMARY KEY (memory_id, arguments, quote)
) STRICT;

ALTER TABLE workspaces ADD COLUMN learning_limit INTEGER;
ALTER TABLE learn_jobs ADD COLUMN requested INTEGER NOT NULL DEFAULT 0;

CREATE TABLE learning_spend (
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    day          INTEGER NOT NULL,
    tokens       INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, day)
) STRICT;

CREATE TABLE dreams (
    agent_id  TEXT PRIMARY KEY REFERENCES agents (id),
    done_seq  INTEGER NOT NULL DEFAULT 0,
    deep_seq  INTEGER,
    requested INTEGER NOT NULL DEFAULT 0,
    attempts  INTEGER NOT NULL DEFAULT 0,
    error     TEXT,
    at        INTEGER,
    suggested INTEGER NOT NULL DEFAULT 0,
    tokens    INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX memories_by_agent ON memories (agent_id, kind, status);
