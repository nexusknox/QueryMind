# Application database migrations

SQL files here are applied in order to QueryMind's **own** database
(`QUERYMIND_DATABASE_PATH`) on startup and embedded into the binary at
compile time by `sqlx::migrate!`.

Name new files `NNNN_description.sql` (e.g. `0001_query_history.sql`).
Never edit a migration after it has been committed; add a new one instead.

These migrations are never run against a user's connected database.
