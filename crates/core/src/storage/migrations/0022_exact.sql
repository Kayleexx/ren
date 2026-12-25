ALTER TABLE approvals ADD COLUMN target TEXT;
ALTER TABLE objectives ADD COLUMN unmet INTEGER NOT NULL DEFAULT 0;

CREATE VIRTUAL TABLE memory_text_next USING fts5 (content, tokenize = 'porter unicode61');
INSERT INTO memory_text_next (rowid, content) SELECT rowid, content FROM memory_text;
DROP TABLE memory_text;
ALTER TABLE memory_text_next RENAME TO memory_text;
