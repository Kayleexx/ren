-- Startup recovery and each agent's next task must not scan finished history.
CREATE INDEX runs_unfinished ON runs (session_id) WHERE status IN ('queued', 'running');
CREATE INDEX sessions_by_agent ON sessions (agent_id);

-- A saved 2 was the old default, not a choice; concurrency is now automatic when absent.
UPDATE workspace_models SET model_json = json_remove(model_json, '$.max_concurrent')
    WHERE json_extract(model_json, '$.max_concurrent') = 2;
