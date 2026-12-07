-- Query history: one row per question asked (or query re-run).
--
-- Result rows are never stored, only what was asked, the SQL that was
-- proposed and what happened to it. Text columns are bounded by the
-- application before insert.
CREATE TABLE query_history (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    question      TEXT    NOT NULL,
    -- NULL when the model asked for clarification, could not answer, or
    -- the AI request failed.
    generated_sql TEXT,
    explanation   TEXT,
    status        TEXT    NOT NULL CHECK (status IN (
                      'succeeded', 'rejected', 'failed',
                      'clarification', 'cannot_answer', 'ai_error')),
    -- The database file name (relative to the databases folder) the
    -- question was asked about.
    database_name TEXT    NOT NULL,
    error_message TEXT,
    row_count     INTEGER,
    elapsed_ms    INTEGER,
    executed_at   TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%S', 'now'))
);
