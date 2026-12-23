CREATE INDEX session_messages_current ON session_messages (run_id, seq)
    WHERE superseded = 0 AND folded < 2;
