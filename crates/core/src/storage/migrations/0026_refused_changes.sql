ALTER TABLE edits ADD COLUMN refused INTEGER NOT NULL DEFAULT 0;
UPDATE edits SET refused = 1 WHERE operation_id IN
    (SELECT operation_id FROM approvals WHERE kind = 'permission' AND status = 'denied');
