# Changelog

All notable changes to the `db-postgres` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `db-postgres@<version>`.

## [Unreleased]

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The engine is rewritten in Rust (`src/proto.rs`, `src/types.rs`, `src/engine.rs`, `src/sql.rs`, `src/ddl.rs`, `src/introspect.rs`, executable `kelbo-db-postgres`, downloaded by Kelbo 3 from the release of the tag) with its own client of the PostgreSQL protocol (cleartext, MD5 and SCRAM-SHA-256 passwords, no TLS as before), so Node.js is no longer needed. The engine is served to the Database section through the core as a `db-engine` provider; the startup parameters (`application_name` Kelbo, 30 s `statement_timeout`, UTF-8), the pool (3 connections, closed after 10 s idle, schema and read-only set on connect, a connection whose query failed is not reused), values as `pg-types` gives them (`int8` and `numeric` as text, `NaN`/`Infinity` as null, `bytea` in hexadecimal, arrays, JSON, points, circles and intervals as objects), cursors read up to the limit, statement classification, schema statements, the table designer, introspection and error messages (with the detail and the SQLSTATE code, connection errors as Node.js writes them) are those of 1.0.0 on `pg` and `pg-cursor`, compared request by request through the Database section (connections and their errors, schemas, tables, structure, rows with search, filters and sorting, about 70 queries over every common type, row changes, the designer with about 40 definitions and 30 migrations, exports). Needs Kelbo 3.0.0-alpha.5. Kelbo 2 keeps installing 1.0.0.
- Differences: the engine's driver in the Database info is `{ "name": "kelbo-postgres", "version": "<extension version>" }` instead of `pg` with its version; `bytea` values inside arrays read as `{ "type": "Buffer", "data": […] }` everywhere, as on Kelbo 2 (on Kelbo 3 the JavaScript engine gave `{ "$buffer": … }` in the data browser and exports); elements of `date[]` arrays are midnight UTC, where `pg-types` used the time zone of the Kelbo process.

## [1.0.0] - 2026-11-12

### Added
- **PostgreSQL engine for the Database section** (Kelbo 2.30): connections direct or through an SSH tunnel, with the database of the connection and its **schemas** in the tree (connection ▸ schema ▸ tables ▸ columns, `public` first); SQL editor with PostgreSQL highlighting and completion, several statements, `?` and `:name` parameters; data browser with search, filters, sorting, inline edit and multiple deletion; export as CSV, JSON or SQL (with the structure rebuilt from the catalog); table designer (types of PostgreSQL, identity columns, indexes, foreign keys, comments) and migrations; MCP reads in a read-only transaction.
- **Safety as for MySQL**: only recognised reads run without confirmation. Classification knows dollar quoting, `E''` strings and `::` casts; `SELECT … INTO`, row locks, data-modifying CTEs and functions with side effects (`nextval`, `setval`, `pg_terminate_backend`, `dblink_exec`, …) ask for confirmation. Read-only connections set `default_transaction_read_only` on the server too.
- Driver `pg` with `pg-cursor`: rows read up to the limit, dates and times as text, `bytea` in hexadecimal, arrays and JSON as JSON.
