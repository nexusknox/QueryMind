# QueryMind

QueryMind is a natural-language assistant for SQLite databases, written in
Rust. Connect a database, ask a question in plain English, and QueryMind
writes the SQL query that answers it, checks that the query is safe and
read-only, runs it and shows the results.

It is built with Axum, SQLx and Askama and works with any OpenAI-compatible
AI provider, including OpenAI or a locally hosted model.

> **Status:** in development. Connecting databases, browsing their schema,
> turning questions into SQL, safely running that SQL, presenting the
> results, follow-up questions and a saved query history work today.
> QueryMind has no login yet, so run it only on your own machine.

## Features

- **Safe database access** — only database files inside a chosen folder can
  be opened, and they are always opened read-only.
- **Schema browser** — tables, views, columns, types, primary and foreign
  keys, indexes and relationships between tables, with a *Refresh schema*
  button for when the file changes.
- **Questions to answers** — ask in plain English and get the SQL query,
  an explanation and the results in a table. If the question is ambiguous,
  QueryMind asks you to clarify; if the database can't answer it, it says so.
- **Follow-up questions** — ask "Only show those from Nairobi" or "Sort
  them by registration date" and QueryMind uses the earlier questions in the
  conversation to understand what you mean. Start over at any time with
  *New conversation* (see [Conversations](#conversations-and-follow-up-questions)).
- **Strictly read-only** — every generated query is checked before it runs,
  and anything other than a single `SELECT` is rejected with an explanation
  (see [How queries are kept safe](#how-queries-are-kept-safe)).
- **Readable results** — a summary of each run (status, rows, time), a
  *Copy SQL* button, and a results table that shows each SQLite type
  distinctly, collapses long text, and scrolls sideways for wide results on
  phones and desktops alike (see [Reading the results](#reading-the-results)).
- **Query history** — every question is saved with its SQL, status,
  database and any error. Review past questions, reopen one to run its SQL
  again, copy the SQL, or delete entries (see [Query history](#query-history)).
- **Resource limits** — queries are stopped after a time limit, and results
  are capped by row count and total size.
- **Privacy** — the AI model only receives the database structure (table and
  column names, types and keys) and, for follow-ups, the earlier questions,
  SQL and outcomes. It never sees your data (result rows) or file paths.
- **API key protection** — the key is never logged and is only ever sent to
  the configured provider address.

## Requirements

- [Rust](https://rustup.rs/) stable (edition 2024, Rust 1.85 or newer)
- A C compiler for the bundled SQLite library
  (Visual Studio Build Tools on Windows, `build-essential` on Debian/Ubuntu)
- An API key for an OpenAI-compatible provider, to ask questions. Without one,
  QueryMind still runs and you can browse schemas, but the question form is
  disabled. OpenAI keys are created at <https://platform.openai.com/api-keys>
  and API usage is billed separately from ChatGPT subscriptions.

## Quick start

1. Put one or more SQLite database files (`.db`, `.sqlite` or `.sqlite3`)
   in a `databases/` folder in the project root. The folder is created on
   first start if it doesn't exist and is ignored by git.
2. Set your API key and start the server:

   ```sh
   export QUERYMIND_AI_API_KEY='sk-...'
   cargo run --release
   ```

   On Windows PowerShell: `$env:QUERYMIND_AI_API_KEY = 'sk-...'`, then
   `cargo run --release`.

3. Open <http://127.0.0.1:4000>.

Run the command from the project root so the `static/` folder (CSS and JavaScript) is found.
QueryMind's own data is stored in `data/querymind.db`, created automatically.

## Using QueryMind

1. **Connect a database:** pick a file from *Available databases* and press
   *Connect*, or type its name (e.g. `shop.db`) and press *Connect*.
2. **Explore the schema:** expand each table to see its columns, keys,
   indexes and which tables reference it. The relationships list links
   between tables. If you change the database from another program, press
   *Refresh schema*.
3. **Ask a question:** type something like *"Which five customers spent the
   most last month?"* and press *Ask*. QueryMind shows one of:
   - a summary (**Succeeded**, rows returned, execution time), the
     generated SQL with a *Copy SQL* button, an explanation, and the
     **results table**;
   - **Rejected — not run** if the SQL was not a single read-only `SELECT` over
     tables in the database — it is never run, and the reason is shown;
   - **Failed** (*The query could not be completed*) if it ran too long,
     built a value over the size limit, or SQLite reported an error (e.g. a
     misspelt column), together with a suggestion of what to try next;
   - a clarifying question if yours was ambiguous, or an explanation of why
     the database can't answer it.

   If a result has more rows than the limit, the first rows are shown with a
   note; add "top 10" or similar to your question to narrow it.
4. **Ask a follow-up:** type something that builds on the previous answer,
   such as *"Only show those from Nairobi"*, then *"Sort them by
   registration date"*. Earlier questions appear under **Conversation**
   above the question box, each with its outcome; expand *SQL* to see the
   query. Results marked *Follow-up* used that context.
5. **Start over** with *New conversation* when you change topic, so earlier
   questions no longer influence new ones.
6. **Copy the SQL** with *Copy SQL* to reuse it elsewhere. Without
   JavaScript the button is hidden; select the SQL and copy it by hand.
7. **Switch or disconnect** with the controls at the top of the page.
   This also starts a new conversation.
8. **Look back** under *History* in the header: every question you have
   asked is listed there, newest first.

## Conversations and follow-up questions

QueryMind keeps a conversation per connected database, so you can refine a
question step by step:

```text
Show me all customers.
Only show those from Nairobi.
Sort them by registration date.
```

How it works:

- **What is remembered:** each question, the SQL proposed for it (or the
  clarifying question / "cannot answer" reply) and what happened when it
  ran: succeeded with how many rows and which columns, rejected, or failed
  and why. **Result rows are never stored or sent to the AI model.**
- **What the model receives for a follow-up:** the current schema, the most
  recent 6 turns (up to about 12,000 characters, oldest turns dropped
  first, long SQL shortened) and the new question.
- **Earlier SQL is not trusted.** The model is told that earlier queries
  may be wrong, to check every name against the current schema and not to
  repeat a query that was rejected or failed. Every new query goes through
  the same validation as a first question and is checked on its own (see
  [How queries are kept safe](#how-queries-are-kept-safe)).
- **Answering a clarification:** if QueryMind asked "Do you mean the number
  of orders or their total value?", just reply "their total value".
- **Starting over:** *New conversation* clears the history. Connecting,
  switching or disconnecting a database also starts a fresh conversation.
- **Lifetime:** conversations are kept in memory, show up to the last 50
  questions, and are lost when QueryMind restarts. Saved history is
  planned for a later version.

## Query history

Every question asked about a connected database is saved in QueryMind's
own database (`QUERYMIND_DATABASE_PATH`), so the history survives
restarts. Each entry records:

- the question,
- the generated SQL (if the model wrote any) and its explanation,
- when it was asked (UTC),
- the status: *Succeeded*, *Rejected*, *Failed*, *Asked to clarify*,
  *Cannot answer* or *AI error*,
- the database file it was asked about,
- the error message for rejected or failed queries and AI errors, and the
  row count and time for queries that ran.

**Result rows are never saved**, because they may hold private data and
can be large. Questions asked with no database connected, or rejected
before reaching the AI model (e.g. an empty question), are not saved.

On the **History** page (`/history`) you can:

- **review** past questions, 25 per page, each with its status, database
  and time, and expand *SQL* to see the query;
- **copy** a saved query with *Copy SQL*;
- **reopen** an entry with *Open*. Its page shows the full question, SQL,
  explanation and any error, plus:
  - *Run this query again*: checks the saved SQL again with the same
    validation as a new query and runs it on the current contents of the
    database. The original database must be connected. Each run is saved as
    a new history entry. Saved SQL is never trusted just because it ran
    before.
  - *Ask again*: sends the question to the AI model for a fresh answer.
- **delete** one entry with *Delete*, or everything with *Delete all
  history* (tick the confirmation box first).

The newest 1,000 entries are kept; older ones are removed automatically.
Each saved run is also written to the server log (entry id, status and
database name; never the question text).

## Reading the results

| What you see                  | Meaning                                                    |
|-------------------------------|------------------------------------------------------------|
| `NULL` in small grey italics  | A real SQL `NULL` (the text "NULL" is shown as normal text) |
| `(empty)` in grey italics     | An empty string                                            |
| Right-aligned numbers         | `INTEGER` values; `REAL` values always show a decimal point (`20.0`) |
| `BLOB · 1.2 KB`               | Binary data; only its size is shown                        |
| Text ending in `…` with *show all* | Long or multi-line text; click to expand the full value |

- Under each column name is the type of the values it holds: `integer`,
  `real`, `number` (integers and reals), `text`, `blob`, `null` (only NULLs)
  or `mixed`.
- The `#` column numbers the rows and stays visible while scrolling sideways.
- Wide tables scroll sideways (shadows at the edges show there is more), and
  the header stays visible when scrolling down a long result.
- Results are capped by `QUERYMIND_MAX_ROWS` and `QUERYMIND_MAX_RESULT_KB`;
  when a cap is reached the row count says *(limit reached)* and a note
  explains how to narrow the question.
- All values are HTML-escaped, so data that looks like HTML is shown as text.

## How queries are kept safe

The AI model never touches the database: it only receives the schema and
returns proposed SQL. QueryMind then runs every query through the same
pipeline, and each layer works on its own:

1. **SQL parser.** The SQL is parsed with a real SQLite-dialect parser
   (`sqlparser`). It must be exactly one statement, and that statement must
   be a `SELECT` (optionally with `WITH` and `UNION`). `INSERT`, `UPDATE`,
   `DELETE`, `REPLACE`, `CREATE`, `DROP`, `ALTER`, `ATTACH`, `DETACH`,
   `PRAGMA`, `VACUUM`, transactions and multiple statements are rejected.
   Every table must exist in the connected database; table-valued functions
   such as `pragma_table_info()` and functions such as `load_extension()`
   are refused.
2. **SQLite authorizer.** The query runs on a connection where SQLite
   itself is told to deny any action other than reading tables and calling
   ordinary functions. If the parser ever missed something, SQLite refuses
   to compile the statement.
3. **Read-only connection.** The database file is opened read-only with
   SQLite's `query_only` setting, so SQLite cannot write to it.
4. **Limits.** A query is interrupted when it exceeds the time limit;
   results stop at the row and size limits; and SQLite refuses to build any
   single value larger than the size limit.

Rejected queries and errors are explained on the page. Error messages never
include file paths.

## Configuration

All settings are environment variables and are optional.

| Variable                    | Default                     | Purpose                                         |
|-----------------------------|-----------------------------|-------------------------------------------------|
| `QUERYMIND_AI_API_KEY`      | *(none)*                    | AI provider API key; questions disabled without it |
| `QUERYMIND_AI_BASE_URL`     | `https://api.openai.com/v1` | OpenAI-compatible API address                   |
| `QUERYMIND_AI_MODEL`        | `gpt-4.1-mini`              | Model name                                      |
| `QUERYMIND_AI_TIMEOUT_SECS` | `30`                        | Time limit for each AI request (1–300)          |
| `QUERYMIND_QUERY_TIMEOUT_SECS` | `5`                      | Time limit for running one query (1–60)         |
| `QUERYMIND_MAX_ROWS`        | `500`                       | Rows shown before a result is cut off (1–10000) |
| `QUERYMIND_MAX_RESULT_KB`   | `1024`                      | Result size limit in KB (16–16384)              |
| `QUERYMIND_DATABASES_DIR`   | `databases`                 | Folder of databases you can connect to          |
| `QUERYMIND_BIND_ADDR`       | `127.0.0.1:4000`            | Address and port to listen on                   |
| `QUERYMIND_DATABASE_PATH`   | `data/querymind.db`         | QueryMind's own database                        |
| `QUERYMIND_STATIC_DIR`      | `static`                    | Folder with CSS and JavaScript files            |
| `RUST_LOG`                  | `querymind=info,tower_http=info` | Log level filter                           |

`QUERYMIND_AI_BASE_URL` must use `https://`, except for addresses on your own
machine (e.g. `http://localhost:11434/v1` for a local model server). The
provider must support the Chat Completions API with JSON responses.

## Tests

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Tests use temporary databases and a stand-in AI provider running locally;
they never call a real AI service and need no API key.

## Project layout

```text
migrations/     QueryMind's own database migrations
src/
  main.rs       startup: configuration, logging, database, server
  config.rs     environment variable settings
  connections/  allowed folder, read-only connections, active connection
  schema/       reads tables, columns, keys and relationships
  ai.rs         OpenAI-compatible API client
  sql_generation.rs  prompt building and checking the model's reply
  conversation.rs    conversation history and the context sent with follow-ups
  history.rs    saved query history in QueryMind's own database
  query/        SQL validation, the SQLite authorizer and limited execution
  handlers/     routes and request handlers (query_view.rs formats results)
templates/      Askama HTML templates
static/         CSS and the copy-to-clipboard script
tests/          integration tests
```
