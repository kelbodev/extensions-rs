# Changelog

All notable changes to the `mongo-client` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `mongo-client@<version>`.

## [Unreleased]

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.0] - 2026-12-26

### Changed
- The section and the widget are native (`ui.json`, `widget.json`) and the web files (`view.html`, `view.js`, `sidebar.html`, `style.css`, `widget.js`) are gone. Needs Kelbo 3.0.0-alpha.8. New routes under `/native/`: `conns` (connections by folder, or the locked vault), `view?conn=&db=&coll=` (the connection with its badges and its databases, the open one with its collections), `docs` (a page of documents with filter, sort, projection, page size and skip, each row with its `_id` and a one-line summary in mongosh syntax, and the whole page as text), `structure`, `indexes`, `result?conn=` (the last statement's result), `options` (folders, projects and tunnels for the connection window), `widget?project=`, and `POST /native/:op` (`newConn`, `editConn`, `saveConn`, `deleteConn`, `testConn`, `saveFolder`, `deleteFolder`, `shell`, `history`, `openDoc`, `saveDoc`, `deleteDoc`, `dropCollection`, `createCollection`, `createIndex`, `dropIndex`, `operation`). Every change still goes through the preview and its confirmation token: the native window shows the exact operation (`ui.confirm` with its code) and runs it with the token (`then`).
- Not in the native section yet: the editable table cells, export downloads, the import of connections, the master-password window (the core's vault panel is used), renaming a collection and the statement autocomplete.

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs`, `src/runner.rs`, `src/mongosh.rs`, `src/ejson.rs`, executable `kelbo-mongo-client`, downloaded by Kelbo 3 from the release of the tag) on the official MongoDB Rust driver: same routes, answers, errors, confirmation tokens, export downloads (JSON, CSV, mongosh script), `mongoConnections` and `mongoFolders` sections, vault handling and MCP tools as 1.6.0, compared request by request against the JavaScript version on a real `mongod`. The commands sent to the server are the ones the Node.js driver sends (find, aggregate, count, bulk writes, indexes, collections), and Extended JSON, the mongosh parser, `Decimal128` and date parsing follow js-bson and V8, error messages included. Needs Kelbo 3.0.0-alpha.5. Kelbo 2 keeps installing 1.6.0.
- Known differences, from the driver or the runtime rather than the extension: error messages of the driver (an unreachable server says `I/O error: Connection refused (os error 111)` instead of `connect ECONNREFUSED 127.0.0.1:1`; server selection and authentication messages are worded by the Rust driver); invalid JSON is reported with the Rust parser's message (`key must be a string (line 1 column 2)`), line and column unchanged; whole doubles between 2^64 and 10^21 come out in exponent form (`1e+20`); `ISODate(...)`, `new Date(...)` and `$date` strings accept the ISO 8601 forms only (V8 also read some non-standard date formats); lone UTF-16 surrogates in strings become U+FFFD; the order of the BSON types listed for a field in *Structure* follows the random sample, as before.
- Fixed by the rewrite: documents holding a regular expression with the `s` or `x` option made reads fail with *The regular expression option [g] is not supported*; they are returned as `$regularExpression` with their options.

## [1.6.0] - 2026-11-09

### Changed
- **Follows the color theme** (Kelbo 2.26): mongosh editor and document highlighting, autocomplete menu and changed cells use the core's theme variables instead of fixed colors, so they read well with *Kelbo Light*, *Kelbo Dim* or any other theme. Requires Kelbo 2.26 or later.

## [1.5.0] - 2026-11-06

### Changed
- **Lucide icons instead of emoji** (Kelbo 2.25): the tab, the buttons, menus, badges and the dashboard widget use the icons bundled in the Kelbo core, coloured like the text around them; the manifest `icon` is a Lucide name. Requires Kelbo 2.25 or later.

## [1.4.0] - 2026-11-01

### Added
- The connections linked to a project are listed in Kelbo's 📁 Projects panel before the project is removed (`projectLinks`, Kelbo ≥ 2.18; ignored by older versions).

## [1.3.0] - 2026-11-01

### Added
- **Project and dashboard widget**: a connection can be linked to a project (Project field, like the Database section); the **MongoDB** widget of the Kelbo project dashboard (Kelbo 2.17) lists the connections of the project with their test (not those through a tunnel, which the test would open) and opens one in the section.

## [1.2.1] - 2026-10-28

### Changed
- Kelbo, the new name of DevDock: texts, MCP tool descriptions and the MongoDB `appName` say Kelbo; package `kelbo-ext-mongo-client`; manifest field `"kelbo"` next to `"devdock"` (same range, read by Kelbo before 2.13).

## [1.2.0] - 2026-10-24

### Changed
- The whole section needs the DevDock master password, like the Database section: while the vault is locked (or not created yet) the sidebar shows *Unlock*, connections and folders cannot be listed, added or imported, and every route answers `423`.

### Fixed
- Clicks lost on the buttons of the results (Save of the edited cells, pages, view switch) when a cell being edited lost the focus: the results are redrawn with DevDock's `ctx.ui.patch` (DevDock 2.3; a plain redraw with older versions), and the double click on cells is handled once on the container.

## [1.1.0] - 2026-10-24

### Added
- Same features as DevDock's Database section (DB client):
  - **Sidebar**: connections grouped in folders (`mongoFolders`, one level: 📁+, rename and delete from ⋯ or right click, Folder field of the connection), tree filter on connections, databases and collections, master password menu (🔒: change, automatic lock, lock now), import of connections from a file exported with another master password (⤒, passwords re-encrypted with yours).
  - **Connection workspace**: header with user@host / database and badges (read-only, no password, missing tunnel), test, edit, delete; active database selector; result limit.
  - **mongosh editor** with highlighting and suggestions (Ctrl+Space: collections, methods, cursor modifiers, `$` operators, shell constructors), run with Ctrl/Cmd+Enter (selection or whole text), session history. Supported: `db.coll.find/findOne/aggregate/countDocuments/estimatedDocumentCount/distinct/getIndexes/stats`, cursor `sort/limit/skip/projection/count/explain/hint/collation`, writes (`insertOne/insertMany/updateOne/updateMany/replaceOne/deleteOne/deleteMany/findOneAnd…/bulkWrite/createIndex(es)/dropIndex(es)/drop/renameCollection`, `$out`/`$merge` aggregations), `db.getCollectionNames/getCollectionInfos/stats/version/runCommand/adminCommand/createCollection/createView/dropDatabase`, `db.getSiblingDB()`, `db.getCollection()`, `show dbs`, `show collections`, `use`. Values in shell syntax (unquoted keys, `'…'` strings, `/regex/i`, `ObjectId()`, `ISODate()`, `NumberLong()`, `NumberDecimal()`, `UUID()`, `Timestamp()`, …), read without running any code. Writes, and `runCommand` outside a list of read commands, are shown with the number of documents the filter matches and run only after confirmation (dropping a collection or a database asks to type its name).
  - **Documents as JSON or Table** (top-level fields as columns, sort by clicking a column); in the table, double click edits a cell (Tab to the next one), objects and arrays open a JSON dialog; changes of several documents are saved together with one confirmation (`bulkWrite` of `$set`). `find`/`findOne` results of the editor can be edited and deleted the same way. **→ Editor** copies the browser's filter, sort and projection as a `find()`.
  - **Export** as JSON, CSV (top-level fields, nested values as JSON) or mongosh script (`insertMany`): whole collection, filtered documents, or the `find`/`aggregate` of the editor.
  - **Collections and indexes**: new collection (and database) with capped size, JSON Schema validator, validation level and action; rename; new index (keys, unique, sparse, TTL, partial filter, name) and drop; drop database. **Structure** of a collection: statistics, schema inferred from a sample of 500 documents (field paths, types, presence), indexes with their size, options.
- MCP tool `mongo_client_aggregate`: read-only aggregation pipelines (`$out`/`$merge` refused), at most 100 documents.

### Changed
- Export route `POST /connections/:id/export` (`format`: `json`, `csv`, `js`; a collection with filter, sort and projection, or a `code` statement) replaces the per-collection one.

## [1.0.0] - 2026-10-24

### Added
- MongoDB connections (section `mongoConnections`): host and port, connection string (`mongodb://`, `mongodb+srv://`) or an SSH tunnel of the Tunnels extension; user, authentication database, default database, TLS, read-only. Passwords are encrypted with the DevDock master password (core vault) and never stored in the URI.
- Sidebar tree connection ▸ database ▸ collections with sizes and estimated counts; context menus to test, refresh, edit and delete connections, open, export and drop collections.
- Document browser: filter, sort and projection as Extended JSON, page size and pages, total count, documents shown in mongosh syntax (`ObjectId(…)`, `ISODate(…)`, `NumberLong(…)`), copy as JSON.
- Changes always confirmed: insert one or many documents, replace a document, delete the selected documents, drop a collection (typing its name). The server shows the exact operation and runs it only with the confirmation token bound to it; read-only connections refuse every change.
- 64-bit integers keep all their digits and stay `Long` after an edit.
- Export of a collection or of the filtered documents as a JSON array (streamed, up to 100,000 documents); index list.
- MCP tools (read-only, vault unlocked from the UI): `mongo_client_connections`, `mongo_client_databases`, `mongo_client_collections`, `mongo_client_find`, `mongo_client_count`.
- Export/Import checkbox "MongoDB connections" (connections and the vault).
