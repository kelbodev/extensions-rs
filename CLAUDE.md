# extensions-rs — notes for Claude Code

The built-in extensions of Kelbo 3 (core in `kelbodev/core-rs`). Moved from Kelbo 2 (`SOURCE`); each one is rewritten in Rust in its folder (a crate compiled into Kelbo 3, interface in `api/`, see README "Extensions in Rust"). Done: `env`, `tunnels`, `dashboard`, `mock-server`, `npm`, `git`, `http-client`, `db-client`, `db-mysql`.

All the installable extensions of Kelbo 3 are in `installable/<code>/` (executables of their own in Rust, or JavaScript run in `node-host`: only `docker` and `db-oracle` still have a JavaScript backend; Kelbo 3 reads its catalog only from here, kelbo-extensions is the separate one of Kelbo 2) (README "Installable extensions"): each change goes in the `## [Unreleased]` of the extension's own `CHANGELOG.md`; releases only through `npm run release <code> <level>` (tag `<code>@<version>`, whose push builds the executables); tests use `require('../../testkit')` (`installable/testkit.js`). Catalog in `index.json` (installable extensions only): after changing a manifest run `npm run catalog` and commit it.

- Commit messages in Italian; README, CHANGELOG and docs in English. UI text only in the catalogs (`<code>/i18n/<lang>.json`, Italian is the source and must be complete).
- The extension contract is `docs/EXTENSIONS.md` of Kelbo 2: an extension keeps its HTTP API, its `config.json` sections and its translations, so Kelbo 2 and the frontend keep working with the same data.
- Every change goes in `CHANGELOG.md` (`## [Unreleased]`, with the extension's code); core-rs bundles a commit of this repository (`EXTENSIONS_SOURCE`) at its next release.
- Tests: `KELBO_SERVER=<kelbo executable> npm test` (or a built `../core-rs`); tests use `require('../../testkit')`, which starts Kelbo 3 with these extensions as the built-in ones.
- A Rust rewrite must answer exactly as the JavaScript it replaces (JSON key order included): compare the two before removing the JavaScript. Before committing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and the JavaScript tests against a core-rs built with this checkout (README).
- Validate every value that reaches a command or a path; never modify the user's `config.json` in tests.
