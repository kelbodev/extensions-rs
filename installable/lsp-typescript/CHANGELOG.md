# Changelog

All notable changes to the `lsp-typescript` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `lsp-typescript@<version>`.

## [Unreleased]

## [2.0.0] - 2026-12-26

### Changed
- **Kelbo 3 only.** The provider is rewritten in Rust (`src/main.rs`, executable `kelbo-lsp-typescript`, downloaded by Kelbo 3 from the release of the tag), so it no longer needs `node-host`: Kelbo 3 starts Node.js only for the language server itself, while a TypeScript or JavaScript file is open. Same answers as 1.1.0 (the TypeScript of the project from the file's folder upwards, `tsc --lsp --stdio` from TypeScript 7, `typescript-language-server` on the project's `tsserver` before it, the same settings, inlay hints and preferences, the same reasons when it can't start), compared request by request on TypeScript 4 to 7 projects, broken `package.json` files and projects without TypeScript. `typescript-language-server` stays an npm dependency, installed with the extension. Needs Kelbo 3.0.0-alpha.5. Kelbo 2 keeps installing 1.1.0.
- The language server is started with the Node.js Kelbo 3 uses for `node-host` (`KELBO_NODE`, otherwise `node` in the `PATH`); without one, the editor says so (`no_node`).

## [1.1.0] - 2026-12-23

### Added
- Parameter names next to the arguments (inlay hints), with both TypeScript 7 and typescript-language-server; no name when the argument already has the name of the parameter (editor 2.2 or later).

## [1.0.0] - 2026-12-23

### Added
- **TypeScript and JavaScript language server for the Editor** (editor 2.1 or later, Node 20 or later): `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs` and `.cjs` files get completion of members and auto-imports, type and documentation on hover, the signature of the function while you write its arguments, go to definition (F12 or Ctrl/⌘+click, also into other files), references (Shift+F12), rename across the project (F2) and the type errors of the compiler while you type, next to the ESLint ones.
- **Always the project's own TypeScript**, looked up from the file's folder upwards (so monorepos work too): with TypeScript 7 or later the native language server that comes with it (`tsc --lsp --stdio`); up to TypeScript 6, [typescript-language-server](https://github.com/typescript-language-server/typescript-language-server) 5.3.0 (installed with the extension) on the project's `tsserver`. Without TypeScript in the project the editor says so in the status bar.
