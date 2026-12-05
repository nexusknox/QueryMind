# QueryMind

QueryMind is a natural-language assistant for SQLite databases, written in
Rust. Connect a database, ask a question in plain English, and QueryMind
reads the database's structure and proposes the SQL query that answers it,
with an explanation.

It is built with Axum, SQLx and Askama and works with any OpenAI-compatible
AI provider, including OpenAI or a locally hosted model.

> **Status:** in development. Connecting databases, browsing their schema
> and generating SQL from questions work today. The proposed SQL is **shown
> but not run yet** — validating and running queries, result tables,
> follow-up questions and query history are planned. QueryMind has no login
> yet, so run it only on your own machine.

## Features

- **Safe database access** — only database files inside a chosen folder can
  be opened, and they are always opened read-only.
- **Schema browser** — tables, views, columns, types, primary and foreign
  keys, indexes and relationships between tables, with a *Refresh schema*
  button for when the file changes.
- **Questions to SQL** — ask in plain English and get a proposed SQL query
  with an explanation. If the question is ambiguous, QueryMind asks you to
  clarify; if the database can't answer it, it says so.
- **Privacy** — the AI model only receives the database structure (table and
  column names, types and keys). It never sees your data or file paths.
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

Run the command from the project root so the `static/` folder (CSS) is found.
QueryMind's own data is stored in `data/querymind.db`, created automatically.

## Using QueryMind

1. **Connect a database:** pick a file from *Available databases* and press
   *Connect*, or type its name (e.g. `shop.db`) and press *Connect*.
2. **Explore the schema:** expand each table to see its columns, keys,
   indexes and which tables reference it. The relationships list links
   between tables. If you change the database from another program, press
   *Refresh schema*.
3. **Ask a question:** type something like *"Which five customers spent the
   most last month?"* and press *Ask*. QueryMind shows:
   - the proposed SQL query and an explanation of how it answers the
     question, or
   - a clarifying question if yours was ambiguous, or
   - an explanation of why the database can't answer it.
4. **Switch or disconnect** with the controls at the top of the page.

The generated SQL is not checked or run in this version. Review it before
running it yourself, for example with the `sqlite3` command-line tool.

## Configuration

All settings are environment variables and are optional.

| Variable                    | Default                     | Purpose                                         |
|-----------------------------|-----------------------------|-------------------------------------------------|
| `QUERYMIND_AI_API_KEY`      | *(none)*                    | AI provider API key; questions disabled without it |
| `QUERYMIND_AI_BASE_URL`     | `https://api.openai.com/v1` | OpenAI-compatible API address                   |
| `QUERYMIND_AI_MODEL`        | `gpt-4.1-mini`              | Model name                                      |
| `QUERYMIND_AI_TIMEOUT_SECS` | `30`                        | Time limit for each AI request (1–300)          |
| `QUERYMIND_DATABASES_DIR`   | `databases`                 | Folder of databases you can connect to          |
| `QUERYMIND_BIND_ADDR`       | `127.0.0.1:4000`            | Address and port to listen on                   |
| `QUERYMIND_DATABASE_PATH`   | `data/querymind.db`         | QueryMind's own database                        |
| `QUERYMIND_STATIC_DIR`      | `static`                    | Folder with CSS files                           |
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
  handlers/     routes and request handlers
templates/      Askama HTML templates
static/         CSS
tests/          integration tests
```
