# Changelog

Changes to the built-in extensions of Kelbo 3, with the extension's code. A release of Kelbo 3 bundles the commit recorded in its `EXTENSIONS_SOURCE`.

## [Unreleased]

- `db-mysql`: MySQL 8 users with `caching_sha2_password` connect again without TLS: the server's RSA key is requested as mysql2 did up to 3.24 (from 3.27 it is off by default, and the login failed until the server had the password cached). Kelbo 3.0.0-alpha.2 bundled mysql2 3.27.
- `db-client` tests: when the throw-away MySQL does not start, the tests fail with its log instead of hanging; it starts as root too (`--user=root`, as for MariaDB), so the MySQL tests run in containers and CI; the test kit gives Kelbo a Git identity (`GIT_AUTHOR_*`, `GIT_COMMITTER_*` on `example.invalid`), so the Git tests pass without a global `user.email`; the batch test compares a session variable with an explicit collation (MySQL 8 refused to mix `utf8mb4_0900_ai_ci` and `utf8mb4_unicode_ci`).
- All: moved here from Kelbo 2 (`extensions/` of `kelbodev/kelbo` at 2.59.0, commit in `SOURCE`), unchanged apart from the tests, which use `testkit.js` and run against Kelbo 3: `dashboard`, `tunnels`, `npm`, `git`, `env`, `db-client`, `db-mysql`, `http-client`, `mock-server`.
