# Changelog

All notable changes to the `db-sqlite` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `db-sqlite@<version>`.

## [Unreleased]

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The engine is rewritten in Rust (`src/engine.rs`, `src/sql.rs`, `src/ddl.rs`, executable `kelbo-db-sqlite`, downloaded by Kelbo 3 from the release of the tag) with SQLite built into the executable (rusqlite, SQLite 3.50), so Node.js is no longer needed. The engine is served to the Database section through the core as a `db-engine` provider; statement classification, schema statements, the table designer with its rebuilds, introspection, values (numbers bound as `REAL`, integers beyond 2^53 refused, binaries as hex), error messages and codes (`SQLITE_<extended code>`) and the options the file is opened with (foreign keys on, double-quoted strings refused, 5 s busy timeout) are those of 1.0.0 on `node:sqlite`, compared request by request through the Database section (connections, tests, tables, structure, rows with search, filters and sorting, about 60 queries, row changes, the designer with about 40 definitions and 25 migrations, exports). Needs Kelbo 3.0.0-alpha.5. Kelbo 2 keeps installing 1.0.0.
- Differences: the engine's driver in the Database info is `{ "name": "SQLite", "version": "3.50.2" }` instead of `node:sqlite` with the Node.js version, and the connection test reports the bundled SQLite version; `VACUUM` (and other statements that need no statement in progress) right after a query cut by the row limit now works, where `node:sqlite` answered *cannot VACUUM - SQL statements in progress*; an export reads the file through a connection of its own, so the other requests do not wait for it.

## [1.0.0] - 2026-11-12

### Added
- **SQLite engine for the Database section** (Kelbo 2.30, Node 22.13 or later): a connection is a `.sqlite`/`.db` file, with a path relative to the folder of the linked project (it can't leave it) or absolute; read-only connections open the file read-only. Built on Node's `node:sqlite`: nothing native to compile, and the real file is read and written, so the application's changes are seen at once. The main database and the `ATTACH`ed ones in the tree; queries with the origin of the columns (editable results), data browser, export (the original `CREATE TABLE` of the file), MCP reads in a transaction rolled back.
- **Table designer that works around `ALTER TABLE`**: renames, new and dropped columns are plain `ALTER TABLE`s; a change of type, NULL, default or keys rebuilds the table as SQLite recommends — new table, copy of the data, old one dropped, new one renamed, indexes recreated, `foreign_key_check` — in one transaction with foreign keys suspended, shown in full before it runs.
- **Safety as for the other engines**: `PRAGMA` is a read only when it queries one of the pragmas that change nothing; `ATTACH`, `VACUUM`, `REPLACE`, `load_extension()` and writing pragmas ask for confirmation.
