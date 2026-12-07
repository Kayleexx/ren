ALTER TABLE workspaces ADD COLUMN is_default INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX one_default_workspace ON workspaces (is_default) WHERE is_default = 1;

-- Immutable versions; a run records the settings it resolved.
CREATE TABLE workspace_models (
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    version      INTEGER NOT NULL,
    model_json   TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, version)
) STRICT;

ALTER TABLE agents ADD COLUMN request_id TEXT;
CREATE UNIQUE INDEX agents_by_request ON agents (request_id);

ALTER TABLE runs ADD COLUMN input TEXT NOT NULL DEFAULT '';
ALTER TABLE runs ADD COLUMN config_json TEXT;
ALTER TABLE runs ADD COLUMN result TEXT;
ALTER TABLE runs ADD COLUMN error TEXT;
CREATE INDEX runs_by_session ON runs (session_id, status);

ALTER TABLE session_messages ADD COLUMN tool_calls_json TEXT;
ALTER TABLE session_messages ADD COLUMN tool_call_id TEXT;
ALTER TABLE session_messages ADD COLUMN invocation_id TEXT REFERENCES model_invocations (id);
CREATE INDEX session_messages_by_run ON session_messages (run_id);

ALTER TABLE tool_operations ADD COLUMN invocation_id TEXT REFERENCES model_invocations (id);
ALTER TABLE tool_operations ADD COLUMN call_id TEXT;
CREATE UNIQUE INDEX tool_operations_by_call ON tool_operations (invocation_id, call_id);
CREATE INDEX tool_operations_by_task ON tool_operations (task_id);
CREATE INDEX attempts_by_task ON attempts (task_id);
CREATE INDEX model_invocations_by_attempt ON model_invocations (attempt_id);
