CREATE TABLE dismissed (
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    digest       BLOB NOT NULL,
    at           INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, digest)
) STRICT;

CREATE TABLE upkeep (name TEXT PRIMARY KEY) STRICT;
INSERT INTO upkeep (name) VALUES ('review-untrusted');
