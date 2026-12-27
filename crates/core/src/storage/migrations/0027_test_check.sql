CREATE TABLE test_commands (
    workspace_id TEXT PRIMARY KEY REFERENCES workspaces (id),
    command      TEXT NOT NULL
) STRICT;
CREATE TABLE task_checks (
    run_id    TEXT NOT NULL REFERENCES runs (id),
    place     INTEGER NOT NULL,
    command   TEXT NOT NULL,
    ran_json  TEXT NOT NULL,
    view_json TEXT,
    written   INTEGER,
    after_seq INTEGER,
    feedback  TEXT,
    PRIMARY KEY (run_id, place)
) STRICT;
