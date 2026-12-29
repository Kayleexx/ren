ALTER TABLE memories ADD COLUMN outside INTEGER NOT NULL DEFAULT 0;
UPDATE memories SET outside = 1 WHERE author != 'user' AND id IN (
    SELECT e.memory_id FROM evidence e
    JOIN runs r ON r.id = e.run_id
    JOIN runs w ON w.session_id = r.session_id
    JOIN tasks k ON k.run_id = w.id
    JOIN tool_operations o ON o.task_id = k.id
    WHERE o.status = 'succeeded' AND (o.tool IN ('web_search', 'web_fetch')
        OR json_extract(o.arguments_json, '$.packages') = 1
        OR instr(coalesce(o.outcome_json, ''), '[redacted]') > 0));
