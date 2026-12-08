ALTER TABLE sessions ADD COLUMN title TEXT;
ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN opened INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN attached TEXT;
ALTER TABLE runs ADD COLUMN redo_reason TEXT;

CREATE TABLE context_blocks_next (
    invocation_id TEXT NOT NULL REFERENCES model_invocations (id),
    position      INTEGER NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('instructions', 'rule', 'tools', 'summary',
                      'conversation', 'note', 'request', 'turn', 'change', 'file')),
    source        TEXT NOT NULL,
    revision      INTEGER NOT NULL,
    tokens        INTEGER NOT NULL,
    why           TEXT NOT NULL,
    after_seq     INTEGER,
    PRIMARY KEY (invocation_id, position)
) STRICT;
INSERT INTO context_blocks_next SELECT * FROM context_blocks;
DROP TABLE context_blocks;
ALTER TABLE context_blocks_next RENAME TO context_blocks;
