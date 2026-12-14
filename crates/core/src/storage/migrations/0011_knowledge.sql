CREATE TABLE knowledge_annotations (
    seq INTEGER NOT NULL REFERENCES memory_revisions(seq),
    position INTEGER NOT NULL,
    scope TEXT NOT NULL,
    subject TEXT NOT NULL,
    subject_label TEXT NOT NULL,
    predicate TEXT NOT NULL CHECK (predicate IN ('uses', 'depends_on', 'verifies_with',
        'part_of', 'replaces', 'connects_to', 'primary_store')),
    object TEXT NOT NULL,
    object_label TEXT NOT NULL,
    subject_alias TEXT NOT NULL,
    object_alias TEXT NOT NULL,
    valid_from INTEGER,
    valid_until INTEGER,
    PRIMARY KEY (seq, position),
    CHECK (valid_until IS NULL OR (valid_from IS NOT NULL AND valid_from < valid_until))
) STRICT;
CREATE INDEX knowledge_annotation_from ON knowledge_annotations(scope, subject, seq DESC, position);
CREATE INDEX knowledge_annotation_to ON knowledge_annotations(scope, object, seq DESC, position);
CREATE INDEX knowledge_annotation_from_alias ON knowledge_annotations(scope, subject_alias, seq DESC, position);
CREATE INDEX knowledge_annotation_to_alias ON knowledge_annotations(scope, object_alias, seq DESC, position);

CREATE TABLE knowledge_observations (
    seq INTEGER PRIMARY KEY REFERENCES memory_revisions(seq),
    locator TEXT NOT NULL,
    digest TEXT NOT NULL,
    observed_at INTEGER NOT NULL
) STRICT;

CREATE TABLE knowledge_edges (
    seq INTEGER NOT NULL,
    position INTEGER NOT NULL,
    scope TEXT NOT NULL,
    subject TEXT NOT NULL,
    object TEXT NOT NULL,
    subject_alias TEXT NOT NULL,
    object_alias TEXT NOT NULL,
    PRIMARY KEY (seq, position),
    FOREIGN KEY (seq, position) REFERENCES knowledge_annotations(seq, position) ON DELETE CASCADE
) STRICT;
CREATE INDEX knowledge_from ON knowledge_edges(scope, subject, seq DESC, position);
CREATE INDEX knowledge_to ON knowledge_edges(scope, object, seq DESC, position);
CREATE INDEX knowledge_from_alias ON knowledge_edges(scope, subject_alias, seq DESC, position);
CREATE INDEX knowledge_to_alias ON knowledge_edges(scope, object_alias, seq DESC, position);

CREATE TABLE knowledge_pending (
    seq INTEGER PRIMARY KEY REFERENCES memory_revisions(seq),
    scope TEXT NOT NULL
) STRICT;
CREATE INDEX knowledge_pending_scope ON knowledge_pending(scope);

CREATE TABLE knowledge_rebuild (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    seq INTEGER NOT NULL
) STRICT;

CREATE TABLE knowledge_reads (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    query TEXT NOT NULL,
    fingerprint BLOB NOT NULL,
    has_claims INTEGER NOT NULL CHECK (has_claims IN (0, 1))
) STRICT;
CREATE INDEX knowledge_reads_with_claims ON knowledge_reads(run_id) WHERE has_claims = 1;
CREATE INDEX tool_reads_with_claims ON tool_operations(task_id)
    WHERE superseded = 0 AND json_extract(reads, '$.graph.has_claims') = 1;

CREATE TABLE knowledge_history (
    run_id TEXT NOT NULL REFERENCES runs(id),
    source_run TEXT NOT NULL REFERENCES runs(id),
    PRIMARY KEY (run_id, source_run),
    CHECK (run_id != source_run)
) STRICT;

CREATE TABLE learned_connections (
    memory_id TEXT PRIMARY KEY REFERENCES memories(id),
    source_session TEXT NOT NULL,
    source_seq INTEGER NOT NULL,
    owner TEXT NOT NULL REFERENCES agents(id),
    signature TEXT NOT NULL,
    annotation TEXT NOT NULL,
    UNIQUE (owner, signature),
    FOREIGN KEY (source_session, source_seq) REFERENCES session_messages(session_id, seq)
) STRICT;

ALTER TABLE learn_jobs ADD COLUMN usage TEXT;
