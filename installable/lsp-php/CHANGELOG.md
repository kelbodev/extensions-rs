# Changelog

All notable changes to the `lsp-php` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `lsp-php@<version>`.

## [Unreleased]

## [1.0.0] - 2026-12-23

### Added
- **PHP language server for the Editor** (editor 2.7 or later, Node 20 or later), built on [Intelephense](https://intelephense.com) 1.18.5, installed with the extension: `.php`, `.phtml` and `.inc` files get completion, type and documentation on hover, the signature of the function while you write its arguments, go to definition (also into the framework and `vendor`), references, the outline of the file and the errors of the server while you type. The PHP version comes from `require.php` in the project's `composer.json`. Telemetry of Intelephense is switched off; its index is kept in the extension's data folder. Rename, inlay hints and the other premium features of Intelephense need its licence key and are not enabled.
- **CodeIgniter 3**, recognised from `system/core/CodeIgniter.php` (also with the folders set in `index.php`, or with Composer): what CodeIgniter adds to `$this` at runtime is known in controllers and models — the core classes (`$this->input`, `$this->load`… and their `MY_` extensions), `$this->db`, the libraries of the system and of the application, every model (`$this->user_model`), and the names written in the code (`$this->load->model('admin/role_model', 'roles')` → `$this->roles`). So completion after `$this->`, hover and go to definition work on them, without "undefined property" errors.
- **CodeIgniter 4**, recognised from `vendor/codeigniter4/framework` or `system`: `model('UserModel')`, `service('session')` and `config('App')` with the short name get the right class, so completion and go to definition work on what they return (with `::class` they already did).
- The CodeIgniter declarations are written to the extension's data folder (the project is not touched) every time the server starts: after adding a model or a library, restart the server from the PHP chip in the status bar of the editor.
