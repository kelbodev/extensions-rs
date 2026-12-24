# Kelbo 3 extensions

The built-in extensions of [Kelbo 3](https://github.com/kelbodev/core-rs): the ones every release archive carries in `extensions/`, next to the executable. One folder per extension, with its manifest (`setting.json`), backend, frontend, translations and tests.

| Extension | What it does |
| --- | --- |
| `dashboard` | Home page: widgets of the other extensions |
| `tunnels` | SSH tunnels (`ssh -L`, `autossh` when installed), groups, transports |
| `npm` | npm scripts of the projects, processes and logs |
| `git` | Status, diff, commits, branches, push of the projects' repositories |
| `env` | `.env` files of the projects |
| `db-client` | Database client: connections (also through tunnels), queries, data, migrations; hosts the engines |
| `db-mysql` | MySQL/MariaDB engine of `db-client` |
| `http-client` | HTTP client: collections, environments, OAuth users, `.http` files |
| `mock-server` | Local mock HTTP servers |

**Status: JavaScript, as in Kelbo 2.** They were moved here from Kelbo 2 (`kelbodev/kelbo`, `extensions/` at the commit in [SOURCE](SOURCE), version 2.59.0) and Kelbo 3 runs them through its `node-host`, so Node.js is still needed. Each one will be rewritten in Rust in its folder, keeping its HTTP API, its `config.json` sections and its translations, so that the frontend and Kelbo 2 keep working with the same data. Kelbo 2 keeps its own copy and does not change.

The extension contract is `docs/EXTENSIONS.md` of Kelbo 2; extensions that are installed rather than built in are in [kelbo-extensions](https://github.com/kelbodev/kelbo-extensions).

## Tests

```sh
npm install
KELBO_SERVER=<path of the kelbo executable> npm test
```

Each test starts Kelbo 3 (`--headless`) as a separate process with a temporary config and home, and the extensions of this repository as the built-in ones (`testkit.js`, a wrapper of Kelbo 2's test kit). Without `KELBO_SERVER`, `../core-rs/target/release/kelbo` is used when it exists (a checkout of core-rs next to this one, built with `cargo build --release`). `tests/i18n.test.js` checks every manifest and catalog. The MySQL tests run when `mysqld` is installed (they start a throw-away server with a temporary data folder); otherwise they are skipped.

CI runs the tests against the latest release of Kelbo 3.

## Releases of Kelbo 3

`EXTENSIONS_SOURCE` in core-rs records the commit of this repository that a release of Kelbo 3 bundles: its workflow copies the folders with a `setting.json`, installs their npm dependencies (`--omit=dev`) and leaves the tests out. A change here reaches users with the next release of Kelbo 3, after `EXTENSIONS_SOURCE` is moved to it.

## License

[Apache License 2.0](LICENSE).
