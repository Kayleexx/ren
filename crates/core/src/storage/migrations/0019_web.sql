CREATE TABLE web_search (
    one     INTEGER PRIMARY KEY CHECK (one = 1),
    service TEXT NOT NULL
) STRICT;
