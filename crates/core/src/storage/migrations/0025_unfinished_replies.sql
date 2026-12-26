CREATE TABLE unfinished_replies (
    run_id        TEXT NOT NULL REFERENCES runs (id),
    at            INTEGER NOT NULL,
    invocation_id TEXT NOT NULL REFERENCES model_invocations (id),
    content       TEXT NOT NULL,
    PRIMARY KEY (run_id, at)
) STRICT, WITHOUT ROWID;
