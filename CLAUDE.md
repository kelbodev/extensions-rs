# extensions-rs — notes for Claude Code

The built-in extensions of Kelbo 3 (core in `kelbodev/core-rs`). Moved from Kelbo 2 (`SOURCE`); each one is rewritten in Rust in its folder (a crate compiled into Kelbo 3, interface in `api/`, see README "Extensions in Rust"). Done: `env`, `tunnels`, `dashboard`, `mock-server`, `npm`, `git`, `http-client`, `db-client`, `db-mysql`.

All the installable extensions of Kelbo 3 are in `installable/<code>/` (executables of their own in Rust, or JavaScript run in `node-host`: only `docker` and `db-oracle` still have a JavaScript backend; Kelbo 3 reads its catalog only from here, kelbo-extensions is the separate one of Kelbo 2) (README "Installable extensions"): each change goes in the `## [Unreleased]` of the extension's own `CHANGELOG.md`; releases only through `npm run release <code> <level>` (tag `<code>@<version>`, whose push builds the executables); tests use `require('../../testkit')` (`installable/testkit.js`). Catalog in `index.json` (installable extensions only): after changing a manifest run `npm run catalog` and commit it.

- Commit messages in Italian; README, CHANGELOG and docs in English. UI text only in the catalogs (`<code>/i18n/<lang>.json`, Italian is the source and must be complete).
- The extensions are duplicated: Kelbo 2's stay in kelbo-extensions (web), these are Kelbo 3's and go their own way, with no compatibility with Kelbo 2 to keep. They move to the native interface of Kelbo 3 (core-rs `docs/NATIVE-UI.md`) instead of carrying a web page too. Kelbo 2 is likely to be abandoned: do not design for it.
- Every change goes in `CHANGELOG.md` (`## [Unreleased]`, with the extension's code); core-rs bundles a commit of this repository (`EXTENSIONS_SOURCE`) at its next release.
- Tests: `KELBO_SERVER=<kelbo executable> npm test` (or a built `../core-rs`); tests use `require('../../testkit')`, which starts Kelbo 3 with these extensions as the built-in ones.
- Before committing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and the JavaScript tests against a core-rs built with this checkout (README).
- Validate every value that reaches a command or a path; never modify the user's `config.json` in tests.
