ALTER TABLE runs ADD COLUMN read_seq INTEGER;
ALTER TABLE runs ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE model_invocations ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_messages ADD COLUMN superseded INTEGER NOT NULL DEFAULT 0;

CREATE TABLE context_blocks (
    invocation_id TEXT NOT NULL REFERENCES model_invocations (id),
    position      INTEGER NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('instructions', 'rule', 'tools', 'summary',
                      'conversation', 'note', 'request', 'turn', 'change')),
    source        TEXT NOT NULL,
    revision      INTEGER NOT NULL,
    tokens        INTEGER NOT NULL,
    why           TEXT NOT NULL,
    after_seq     INTEGER,
    PRIMARY KEY (invocation_id, position)
) STRICT;
