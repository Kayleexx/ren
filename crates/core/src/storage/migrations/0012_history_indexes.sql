CREATE INDEX tasks_by_run ON tasks (run_id);
CREATE INDEX session_messages_by_invocation ON session_messages (invocation_id);
CREATE INDEX runs_by_parent_operation ON runs (parent_operation) WHERE parent_operation IS NOT NULL;
CREATE INDEX tool_operations_by_invocation ON tool_operations (invocation_id, call_id);
