# Changelog

All notable changes to the `lsp-php` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `lsp-php@<version>`.

## [Unreleased]

## [2.0.0] - 2026-12-26

### Changed
- **Kelbo 3 only.** The provider and the CodeIgniter stubs are rewritten in Rust (`src/main.rs`, `src/codeigniter.rs`, executable `kelbo-lsp-php`, downloaded by Kelbo 3 from the release of the tag), so it no longer needs `node-host`: Kelbo 3 starts Node.js only for Intelephense, while a PHP file is open. Same answers as 1.0.0 and the same stubs, byte for byte (CodeIgniter 3 with the folders of `index.php`, the subclass prefix, application and system libraries, drivers, models and the names used with `load->model()` and `load->library()`; CodeIgniter 4 with models, configurations and services resolved through `use`, aliases and docblocks), compared on the projects of the tests and on more CodeIgniter 3 and 4 layouts. Intelephense stays an npm dependency, installed with the extension. The tests of the stubs alone are Rust unit tests now. Needs Kelbo 3.0.0-alpha.5. Kelbo 2 keeps installing 1.0.0.
- Intelephense is started with the Node.js Kelbo 3 uses for `node-host` (`KELBO_NODE`, otherwise `node` in the `PATH`); without one, the editor says so (`no_node`).

## [1.0.0] - 2026-12-23

### Added
- **PHP language server for the Editor** (editor 2.7 or later, Node 20 or later), built on [Intelephense](https://intelephense.com) 1.18.5, installed with the extension: `.php`, `.phtml` and `.inc` files get completion, type and documentation on hover, the signature of the function while you write its arguments, go to definition (also into the framework and `vendor`), references, the outline of the file and the errors of the server while you type. The PHP version comes from `require.php` in the project's `composer.json`. Telemetry of Intelephense is switched off; its index is kept in the extension's data folder. Rename, inlay hints and the other premium features of Intelephense need its licence key and are not enabled.
- **CodeIgniter 3**, recognised from `system/core/CodeIgniter.php` (also with the folders set in `index.php`, or with Composer): what CodeIgniter adds to `$this` at runtime is known in controllers and models — the core classes (`$this->input`, `$this->load`… and their `MY_` extensions), `$this->db`, the libraries of the system and of the application, every model (`$this->user_model`), and the names written in the code (`$this->load->model('admin/role_model', 'roles')` → `$this->roles`). So completion after `$this->`, hover and go to definition work on them, without "undefined property" errors.
- **CodeIgniter 4**, recognised from `vendor/codeigniter4/framework` or `system`: `model('UserModel')`, `service('session')` and `config('App')` with the short name get the right class, so completion and go to definition work on what they return (with `::class` they already did).
- The CodeIgniter declarations are written to the extension's data folder (the project is not touched) every time the server starts: after adding a model or a library, restart the server from the PHP chip in the status bar of the editor.
