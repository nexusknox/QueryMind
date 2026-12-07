# QueryMind

QueryMind is a natural-language assistant for SQLite databases, written in
Rust. Connect a database, ask a question in plain English, and QueryMind
writes the SQL query that answers it, checks that the query is safe and
read-only, runs it and shows the results.

It is built with Axum, SQLx and Askama and works with any OpenAI-compatible
AI provider, including OpenAI or a locally hosted model.

QueryMind works with SQLite databases only and never changes them: it
answers questions by reading data, nothing else. It has a single admin
login and is meant for one person or a small trusted team.

## Features

- **Admin login** — every page requires the admin username and password;
  form submissions from other websites are refused (see
  [Security](#security)).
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

## Installing Rust and dependencies

QueryMind needs:

- **Rust** stable, edition 2024 (Rust 1.85 or newer).
- **A C compiler**, because SQLite is compiled into the binary. No separate
  SQLite installation is needed.
- **An API key** for an OpenAI-compatible AI provider, to ask questions.
  Without one QueryMind still runs and you can browse schemas and history,
  but the question form is disabled.

Install Rust with [rustup](https://rustup.rs/):

- **Linux and macOS:**
  `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`
- **Windows:** download and run `rustup-init.exe` from <https://rustup.rs/>.

Then install a C compiler:

- **Debian/Ubuntu:** `sudo apt install build-essential`
- **macOS:** `xcode-select --install`
- **Windows:** the Visual Studio Build Tools with the *Desktop development
  with C++* workload (rustup offers to install them).

Check with `cargo --version`. All Rust libraries are downloaded by Cargo on
the first build. The main ones are:

| Crate | Used for |
|---|---|
| `axum`, `tokio`, `tower-http` | Web server, async runtime, static files |
| `sqlx` (SQLite) | QueryMind's own database and the read-only connections |
| `sqlparser` | Parsing generated SQL before it runs |
| `libsqlite3-sys` | The SQLite authorizer that blocks anything but reads |
| `askama` | HTML templates, with automatic escaping |
| `reqwest` (rustls) | Calling the AI provider over HTTPS |
| `serde`, `serde_json` | Reading forms and the AI provider's JSON |
| `base64`, `subtle` | Reading the login header and comparing passwords in constant time |
| `tracing`, `tracing-subscriber` | Logging |

## Quick start

1. Put one or more SQLite database files (`.db`, `.sqlite` or `.sqlite3`)
   in a `databases/` folder in the project root. The folder is created on
   first start if it doesn't exist and is ignored by git.
2. Choose an admin password (at least 12 characters), set your AI API key
   and start the server:

   ```sh
   export QUERYMIND_ADMIN_PASSWORD='choose-a-long-password'
   export QUERYMIND_AI_API_KEY='sk-...'
   cargo run --release
   ```

   On Windows PowerShell:

   ```powershell
   $env:QUERYMIND_ADMIN_PASSWORD = 'choose-a-long-password'
   $env:QUERYMIND_AI_API_KEY = 'sk-...'
   cargo run --release
   ```

3. Open <http://127.0.0.1:4000> and sign in with username `admin` and your
   password when the browser asks.

Run the command from the project root so the `static/` folder (CSS and
JavaScript) is found. QueryMind's own data (the query history) is stored in
`data/querymind.db`, created automatically. If a setting is wrong,
QueryMind prints what to fix and exits, for example:

```text
error: QUERYMIND_ADMIN_PASSWORD is not set. Choose a password of at least 12 characters; every page requires it
```

Stop the server with Ctrl+C. Requests still running get up to 10 seconds
to finish.

## Connecting a database

QueryMind only opens database files inside the databases folder
(`QUERYMIND_DATABASES_DIR`, default `databases/`):

1. Copy the SQLite file there, e.g. `databases/shop.db`. Files in
   subfolders can be connected by typing their path (e.g. `sales/2026.db`);
   only files directly in the folder are listed.
2. On the homepage, choose *Connect* next to it under *Available
   databases*, or type its name and press *Connect*.

Files are always opened **read-only**. Paths that lead outside the folder
(`../secret.db`, absolute paths, links pointing elsewhere) are refused. One
database is connected at a time; connecting another one switches to it.
Databases with more than 1,000 tables and views, or more than 20,000
columns in total, are refused so their schema can't exhaust memory.

To query a copy of a live database safely, back it up first, e.g.
`sqlite3 live.db ".backup databases/live-copy.db"`.

## AI API configuration

QueryMind talks to any provider with an OpenAI-compatible Chat
Completions endpoint that supports JSON responses.

- **OpenAI:** create a key at <https://platform.openai.com/api-keys> and set
  `QUERYMIND_AI_API_KEY`. The default model is `gpt-4.1-mini`; choose
  another with `QUERYMIND_AI_MODEL`. API usage is billed separately from
  ChatGPT subscriptions.
- **Another hosted provider:** set `QUERYMIND_AI_BASE_URL` to its
  OpenAI-compatible address (it must use `https://`), plus its key and
  model name.
- **A model on your own machine** (for example Ollama):
  `QUERYMIND_AI_BASE_URL=http://localhost:11434/v1`,
  `QUERYMIND_AI_MODEL=<model name>` and any non-empty
  `QUERYMIND_AI_API_KEY`. Plain `http://` is only accepted for `localhost`,
  `127.0.0.1` and `[::1]`.

Each request may take up to `QUERYMIND_AI_TIMEOUT_SECS` (default 30). The
key is never logged, never shown on a page, and only sent to the configured
address (redirects are not followed).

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
  questions, and are lost when QueryMind restarts. Every question is also
  saved to the [query history](#query-history), which does survive
  restarts.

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

## Security

QueryMind treats three things as untrusted: **database schema names**,
**database contents** and **AI replies**.

- **Login.** Every page and form needs the admin username and password
  (HTTP Basic authentication), compared in constant time. Only the CSS and
  JavaScript under `/static` are public. Failed attempts are logged without
  what was typed.
- **Forged requests (CSRF).** Browsers send the login automatically, so a
  form submission (POST) that the browser marks as coming from another site
  (`Sec-Fetch-Site`, or an `Origin` that doesn't match the host) is refused
  with 403.
- **Browser hardening.** Every response has a strict
  Content-Security-Policy (only QueryMind's own scripts and styles,
  no framing), `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`
  and `Referrer-Policy: same-origin`. All text from databases, the AI model
  and users is HTML-escaped. Request bodies over 64 KB are refused.
- **SQL injection and writes.** The AI model never has database access.
  Its SQL passes the four layers in
  [How queries are kept safe](#how-queries-are-kept-safe), including when a
  saved query is run again from the history. QueryMind's own SQL always
  uses fixed statements with bound parameters; table names are never pasted
  into SQL when reading the schema.
- **Prompt injection.** The model receives only the schema, earlier
  questions with their SQL and outcomes, and the new question, never result
  rows, so instructions hidden in database records never reach it. Schema
  names are quoted and kept on one line, and `</` is escaped so a name like
  `x</schema>` can't close its block. The system prompt tells the model that
  the schema, conversation and question are data, not instructions. Even if
  a model obeyed an injected instruction, the SQL it wrote would still be
  validated and run read-only.
- **AI replies** must be a strict JSON object; anything else is rejected,
  and replies over 1 MB are refused.
- **Credentials.** The API key and admin password are never logged or
  shown, and are hidden in debug output. Questions are not logged either;
  only their length.
- **Resources.** Query time, rows and result size are limited (see
  [Configuration](#configuration)); the schema size, conversation length
  (50 turns), history (1,000 entries) and stored text lengths are capped.

The tests in `tests/security.rs` cover the login, cross-site requests,
security headers, write and escape attempts (`DELETE`, `ATTACH`,
`VACUUM INTO`, stacked statements, `load_extension` and more), runaway
queries, and instructions hidden in table names, column names and rows.

**Limitations.** There is no lockout after failed logins, and Basic
authentication sends the password with every request, so outside your own
machine always run QueryMind behind HTTPS (see [Deployment](#deployment)).
There is one shared admin account.

## Configuration

All settings are environment variables. Only `QUERYMIND_ADMIN_PASSWORD` is
required.

| Variable                    | Default                     | Purpose                                         |
|-----------------------------|-----------------------------|-------------------------------------------------|
| `QUERYMIND_ADMIN_PASSWORD`  | *(required)*                | Admin password, at least 12 characters          |
| `QUERYMIND_ADMIN_USER`      | `admin`                     | Admin username (no colons)                      |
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

## Running tests

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Tests use temporary databases and a stand-in AI provider running locally;
they never call a real AI service and need no API key or admin password.

| Test file | Covers |
|---|---|
| `src/**` unit tests | Configuration, SQL validation, the authorizer, prompts, history storage |
| `tests/ask.rs` | Asking questions, results, follow-ups, provider errors |
| `tests/connections.rs` | Connecting databases, the allowed folder, size limits |
| `tests/schema.rs` | Schema display and refresh |
| `tests/history.rs` | Recording, reopening, re-running and deleting history |
| `tests/security.rs` | Login, CSRF, headers, SQL attacks, limits, prompt injection |
| `tests/http.rs` | Pages and static files |

## Deployment

QueryMind runs as a single binary plus the `static/` folder; templates
and migrations are compiled into the binary. A typical Linux setup:

1. **Build** on the server (or a machine with the same OS):
   `cargo build --release`, then copy `target/release/querymind` and the
   `static/` folder to e.g. `/opt/querymind/`.
2. **Create a user and folders:**

   ```sh
   sudo useradd --system --home /opt/querymind querymind
   sudo mkdir -p /opt/querymind/data /opt/querymind/databases
   sudo chown -R querymind: /opt/querymind/data
   ```

   The service only needs to *read* `databases/`; give it write access to
   `data/` only.
3. **Settings** in a root-only file, `/etc/querymind.env` (`chmod 600`):

   ```sh
   QUERYMIND_ADMIN_PASSWORD=...
   QUERYMIND_AI_API_KEY=...
   QUERYMIND_BIND_ADDR=127.0.0.1:4000
   QUERYMIND_DATABASE_PATH=/opt/querymind/data/querymind.db
   QUERYMIND_DATABASES_DIR=/opt/querymind/databases
   QUERYMIND_STATIC_DIR=/opt/querymind/static
   ```

4. **A systemd service**, `/etc/systemd/system/querymind.service`:

   ```ini
   [Unit]
   Description=QueryMind
   After=network-online.target

   [Service]
   User=querymind
   EnvironmentFile=/etc/querymind.env
   ExecStart=/opt/querymind/querymind
   Restart=on-failure
   NoNewPrivileges=true
   ProtectSystem=strict
   ReadWritePaths=/opt/querymind/data
   PrivateTmp=true

   [Install]
   WantedBy=multi-user.target
   ```

   Then `sudo systemctl enable --now querymind`. `systemctl stop` sends
   SIGTERM, which QueryMind handles like Ctrl+C.
5. **HTTPS.** Keep QueryMind on `127.0.0.1` and put a reverse proxy with
   HTTPS in front, e.g. Caddy (`querymind.example.com { reverse_proxy
   127.0.0.1:4000 }`) or nginx with certbot. Pass the original `Host`
   header through, since the cross-site check compares it with `Origin`.
   Consider rate-limiting failed logins at the proxy, for example nginx
   `limit_req` or fail2ban watching for `rejected login attempt` in the
   log.
6. **Backups.** `data/querymind.db` holds the query history; back it up
   with `sqlite3 data/querymind.db ".backup backup.db"`.

## Project layout

```text
migrations/     QueryMind's own database migrations
src/
  main.rs       startup: configuration, logging, database, server, shutdown
  config.rs     environment variable settings
  auth.rs       admin login, cross-site check and security headers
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
