CREATE TABLE kept (
    run_id       TEXT PRIMARY KEY REFERENCES runs (id),
    kept_at      INTEGER NOT NULL,
    checked_at   INTEGER,
    verdict_json TEXT
) STRICT;
