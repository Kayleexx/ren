CREATE TABLE decisions (
    operation_id TEXT    NOT NULL REFERENCES tool_operations (id),
    place        INTEGER NOT NULL,
    run_id       TEXT    NOT NULL REFERENCES runs (id),
    kind         TEXT    NOT NULL CHECK (kind IN ('decided', 'skipped')),
    choice       TEXT    NOT NULL,
    alternatives TEXT    NOT NULL,
    reason       TEXT    NOT NULL,
    unclear      INTEGER NOT NULL,
    basis        TEXT    NOT NULL CHECK (basis IN ('user', 'rule', 'agent')),
    quote        TEXT,
    source       TEXT,
    PRIMARY KEY (operation_id, place)
) STRICT;
CREATE INDEX decisions_by_run ON decisions (run_id);
CREATE TABLE decision_files (
    operation_id TEXT    NOT NULL,
    place        INTEGER NOT NULL,
    path         TEXT    NOT NULL,
    covers       INTEGER NOT NULL,
    hash         TEXT,
    PRIMARY KEY (operation_id, place, path, covers),
    FOREIGN KEY (operation_id, place)
        REFERENCES decisions (operation_id, place) ON DELETE CASCADE
) STRICT;
CREATE TABLE proofs (
    operation_id TEXT    PRIMARY KEY REFERENCES tool_operations (id),
    run_id       TEXT    NOT NULL REFERENCES runs (id),
    command      TEXT    NOT NULL,
    code         INTEGER,
    ran_on       TEXT    NOT NULL,
    changed      INTEGER NOT NULL,
    project_mark TEXT    NOT NULL,
    unkept       TEXT,
    unlimited    INTEGER NOT NULL
) STRICT;
CREATE INDEX proofs_by_run ON proofs (run_id);
