# Changelog

All notable changes to the `lsp-angular` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `lsp-angular@<version>`.

## [Unreleased]

## [2.0.0] - 2026-12-26

### Changed
- **Kelbo 3 only.** The provider is rewritten in Rust (`src/main.rs`, executable `kelbo-lsp-angular`, downloaded by Kelbo 3 from the release of the tag), so it no longer needs `node-host`: Kelbo 3 starts Node.js only for the Angular language service itself, while a template is open. Same answers as 1.0.0 (Angular projects recognised by `angular.json` or `@angular/core`, the language service and TypeScript of the project first and those installed with the extension after, `--disableBlockSyntax` before Angular 17 and `--disableLetSyntax` before 18.1, the Node.js versions the language service needs), compared request by request on Angular 13 to 19 projects. `@angular/language-server` stays an npm dependency, installed with the extension. Needs Kelbo 3.0.0-alpha.5. Kelbo 2 keeps installing 1.0.0.
- The language service is started with the Node.js Kelbo 3 uses for `node-host` (`KELBO_NODE`, otherwise `node` in the `PATH`), and its version is the one checked; without one, the editor says so (`no_node`).

## [1.0.0] - 2026-12-23

### Added
- **Angular language service for the Editor** (editor 2.14 or later, Node 22.22, 24.15 or later), built on `@angular/language-server` 22.3.4, the server of the Angular extension for VS Code, installed with the extension. In the templates of the components — `.html` files and inline `template:` in the `.ts` — it gives the errors of the template while you type (the same as `ng build` with the project's `strictTemplates`), completion of the component's properties and methods, of the inputs and outputs of child components, pipes and `@if`/`@for`/`@let` blocks, type on hover, go to definition from the template to the component (methods, properties, `<app-…>` tags), references and rename that include the templates.
- The project's own `@angular/language-service` and TypeScript are used when installed, otherwise the ones of the extension; the project's Angular version is passed to the server (Angular 14 or later; control-flow blocks off before 17, `@let` before 18.1).
- Only for Angular projects (`angular.json`, or `@angular/core` installed): elsewhere `.html` and `.ts` files are left to the other servers, without an *unavailable* chip. In the `.ts` files it works next to `lsp-typescript`, which keeps the rest of the TypeScript features.
