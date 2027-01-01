# Kelbo 3 extensions

The extensions of [Kelbo 3](https://github.com/kelbodev/core-rs) written in Rust. The built-in ones, in the top-level folders, are those every release archive carries in `extensions/`, next to the executable; the installable ones are in [`installable/`](#installable-extensions-installable). One folder per extension, with its manifest (`setting.json`), backend, frontend, translations and tests.

| Extension | What it does |
| --- | --- |
| `dashboard` | Home page: widgets of the other extensions (**Rust**) |
| `tunnels` | SSH tunnels (`ssh -L`, `autossh` when installed), groups, transports (**Rust**) |
| `npm` | npm scripts of the projects, processes and logs (**Rust**) |
| `git` | Status, diff, commits, branches, push of the projects' repositories (**Rust**) |
| `env` | `.env` files of the projects (**Rust**) |
| `db-client` | Database client: connections (also through tunnels), queries, data, migrations; hosts the engines (**Rust**) |
| `db-mysql` | MySQL/MariaDB engine of `db-client`, with its own client of the MySQL protocol (**Rust**) |
| `http-client` | HTTP client: collections, environments, OAuth users, `.http` files (**Rust**) |
| `mock-server` | Local mock HTTP servers (**Rust**) |

**Status: being rewritten in Rust, one at a time.** They were moved here from Kelbo 2 (`kelbodev/kelbo`, `extensions/` at the commit in [SOURCE](SOURCE), version 2.59.0). The JavaScript ones run in Kelbo 3's `node-host`, so Node.js is still needed for them. Each one is rewritten in Rust in its folder, keeping its HTTP API, its `config.json` sections and its translations, so that the frontend and Kelbo 2 keep working with the same data. Kelbo 2 keeps its own copy and does not change.

## Extensions in Rust

An extension rewritten in Rust is a crate in its folder (`Cargo.toml`, `src/`), next to its manifest, frontend and translations, which stay as they are. Kelbo 3 compiles it into the executable: no `node-host`, no Node.js.

- `api/` is the crate `kelbo-ext`, the interface between the core and the extensions: the trait `Extension` (route handlers by name, streaming routes, MCP tools, config sections, services, `running`, `projectLinks`, `shutdown`, vault lock and reset), `Ctx` (what the core offers: projects, messages, config, events, data folder, extension folder, the vault, the services of other Rust extensions, JavaScript providers, `mcp_bridge` — how to configure an MCP client towards Kelbo: the URL and the stdio bridge `kelbo mcp`, no token, Kelbo 3.0.0-beta.10), `Error` (a name from the extension's catalog, `errors.<name>`, and its parameters, as `ctx.error()`), `Request` (path parameters, query, JSON body, headers), and what `ctx.lib` offered: `validate`, `ports`, `process` (Node-like `spawn`, process groups), `system` (`commandLine`).
- The manifest declares `"backend": { "native": true, "routes": [...] }` instead of `"module"`. The core matches the routes as Express does (`/projects/:id`, decoded parameters, case-insensitive, optional trailing slash) and calls the handler with that name; every handler named in the manifest (routes and `mcp.tools`) must exist, or the extension does not start. Only a built-in extension can use the compiled code (an installed extension with the same code cannot).
- core-rs depends on the crates by git at the commit in its `EXTENSIONS_SOURCE`, so the compiled code and the folders in the release come from the same commit.
- A rewrite must answer exactly as the JavaScript it replaces: same JSON (key order included), same errors, same files written. The extension's JavaScript tests run unchanged against the Rust version; the parser and other pure code get Rust unit tests.

Done: `env`, `tunnels`, `dashboard`, `mock-server`, `npm`, `git`, `http-client`, `db-client`, `db-mysql`.

- A Rust extension can still offer services to JavaScript extensions from a module of its own: `"jsServices": "services.js"` in `backend`, loaded by `node-host` (`db-client` gives the engines written in JavaScript its SQL lexer and schema diff this way).
- A provider can be Rust or JavaScript: `Ctx::provider_object` gives the object of a Rust provider (an `Arc<dyn Any>` to downcast), `Ctx::provider_invoke` and `provider_handle` call the methods of a JavaScript one in `node-host` (results, errors, iterators and objects kept there by handle). `db-client` uses both for its engines.
- A route with `"download": true` writes its body in pieces (`Extension::download`, `Body`), with the status and headers chosen by the handler.

### Installed extensions as executables

An extension that is installed rather than built in (`installable/`) can use the same crate code as its own executable: `runtime/` is the crate `kelbo-ext-process`, whose `run(create)` connects to Kelbo 3 (`KELBO_EXT_RPC`, `KELBO_EXT_SECRET`), gives the extension a `Ctx` that calls the core over JSON-RPC (`api/src/wire.rs`, one message per line, requests both ways) and serves the core's calls to `Extension`. The manifest says `"backend": { "executable": "<name>", "routes": [...] }` and `"kelbo": ">=3", "kelbo3": "<range>"`; the executable is `bin/<name>` (`.exe` on Windows) in the extension folder. Everything works as for a compiled-in extension except `provider_object`: an executable serves its providers as JSON instead (`serves_providers` and `served_call`, `served_invoke`, `served_handle`, `served_start`, `served_stop`, the same shapes as the JavaScript providers), and whoever uses them sees them with `native: false` and calls them through the core; an SSE stream stays open after `stream` returns (keep the `Sse` and write to it later, as with `ctx.sse(res)`), until `end()` or the client leaves. `runtime/examples/demo.rs` is an example covering the whole contract, tested by `runtime/tests/process.test.js` (built with `cargo build -p kelbo-ext-process --example demo`). Protocol and lifetime: docs/ARCHITECTURE.md of core-rs.

The extension contract is `docs/EXTENSIONS.md` of Kelbo 2.

## Installable extensions (`installable/`)

All the extensions of Kelbo 3 that are installed from the Extensions panel rather than built in; Kelbo 3 reads its catalog only from here. In Rust, each an executable of its own built with `kelbo-ext-process`: `agents`, `angular-cli`, `color-picker`, `db-diagram`, `db-mssql`, `db-postgres`, `db-sqlite`, `documents`, `editor`, `jira`, `kubectl`, `lsp-angular`, `lsp-php`, `lsp-typescript`, `mongo-client`, `monitor`, `notes`, `pm2`, `ports`, `script`, `terminal`, `toolbox`. Still in JavaScript: `docker` and `db-oracle`, run by Kelbo 3 in `node-host`, and `calculator`, `swagger`, `theme-dim`, `theme-light`, which have no backend. The language-server providers (`lsp-*`) only tell the editor which language server to start: they share `lsp-support/` (the crate `kelbo-lsp-support`: Node.js found as the core finds it, npm packages looked up as `require.resolve` does, answers in the shapes of `node-host`), and their npm dependencies (the language servers themselves, which are Node.js programs) are installed with the extension as before. Without `docker` and `db-oracle`, Kelbo 3 does not start `node-host` at all. [kelbo-extensions](https://github.com/kelbodev/kelbo-extensions) is the separate catalog of Kelbo 2: it keeps the JavaScript versions of all of them, and a change made here for Kelbo 3 is not carried there (or the other way round) unless it is made in both.

- One folder per extension in `installable/`, with its manifest, frontend, translations, `CHANGELOG.md`, tests and, in Rust, its crate (a member of the root Cargo workspace, using `api/`, `runtime/` and, for the database engines, `db-client/` by path). The npm dependencies of the JavaScript ones are workspaces of the root `package.json`. `npm run vendor:codemirror` rebuilds `installable/editor/vendor/codemirror.min.js` (sources in `scripts/codemirror`). The core's release copies only the top-level folders, so these are never built in.
- The manifest of an extension in Rust says `"kelbo": ">=3"`, `"kelbo3": "<range of Kelbo 3 versions>"` and `"backend": { "executable": "<name>", "module": "kelbo2.js", "routes": [...] }` (`kelbo2.js` is a stub, never loaded: a valid `backend.module` is part of the manifest contract).
- Versions are the tags `<code>@<version>`: `npm run release <code> <patch|minor|major>` bumps `setting.json` and `package.json`, or the crate and `Cargo.lock`, turns `[Unreleased]` of the extension's `CHANGELOG.md` into the version, commits and creates the tag. Pushing the tag of an extension in Rust runs the `Release` workflow (push at most three tags at once: GitHub starts no workflow for a push of more): the executable for Linux x86_64 and arm64, macOS arm64 and Windows x86_64, attached to the tag's GitHub release (`<name>-<target>[.exe]`, `SHA256SUMS`), where Kelbo 3 downloads it from when installing. `npm run catalog` regenerates the catalog, `index.json` (done by the release too; CI checks it is up to date): its link is `https://raw.githubusercontent.com/kelbodev/extensions-rs/main/index.json`.
- Tests use `require('../../testkit')` (`installable/testkit.js`): Kelbo 3 as the server, the top-level folders of this repository as its built-in extensions (`KELBO3_EXTENSIONS` for others), and `build(dir)` to compile the executable into the extension's `bin/` (not committed). They run with the other tests (`npm test`).

## Tests

```sh
npm install
KELBO_SERVER=<path of the kelbo executable> npm test
```

Rust crates: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

Each test starts Kelbo 3 (`--headless`) as a separate process with a temporary config and home, and the extensions of this repository as the built-in ones (`testkit.js`, a wrapper of Kelbo 2's test kit). Without `KELBO_SERVER`, `../core-rs/target/release/kelbo` is used when it exists (a checkout of core-rs next to this one, built with `cargo build --release`). To try the Rust extensions of this checkout, build core-rs with them in place of its pinned commit:

```sh
cd ../core-rs
cargo build --release --no-default-features \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext.path="../extensions-rs/api"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-env.path="../extensions-rs/env"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-tunnels.path="../extensions-rs/tunnels"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-dashboard.path="../extensions-rs/dashboard"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-mock-server.path="../extensions-rs/mock-server"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-npm.path="../extensions-rs/npm"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-git.path="../extensions-rs/git"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-http-client.path="../extensions-rs/http-client"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-db-client.path="../extensions-rs/db-client"' \
  --config 'patch."https://github.com/kelbodev/extensions-rs".kelbo-ext-db-mysql.path="../extensions-rs/db-mysql"'
```

`tests/i18n.test.js` checks every manifest and catalog, and that every error a Rust backend raises (`Error::new(status, "name", …)`) is in the source catalog. The MySQL tests run when `mysqld` is installed (they start a throw-away server with a temporary data folder); otherwise they are skipped.

CI checks the crates (format, clippy, unit tests) and runs the tests against Kelbo 3 built from core-rs `main` with the Rust extensions of the commit under test (every `kelbo-ext*` crate core-rs uses). A new extension crate is compiled in only once core-rs lists it, so its first CI run here fails until that core-rs commit is pushed.

## Releases of Kelbo 3

`EXTENSIONS_SOURCE` in core-rs records the commit of this repository that a release of Kelbo 3 bundles: its workflow copies the folders with a `setting.json`, installs their npm dependencies (`--omit=dev`) and leaves the tests and the Rust sources out (those are compiled into the executable). A change here reaches users with the next release of Kelbo 3, after `EXTENSIONS_SOURCE` is moved to it.

## License

[Apache License 2.0](LICENSE).
