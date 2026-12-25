# Changelog

All notable changes to the `lsp-typescript` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `lsp-typescript@<version>`.

## [Unreleased]

## [1.1.0] - 2026-12-23

### Added
- Parameter names next to the arguments (inlay hints), with both TypeScript 7 and typescript-language-server; no name when the argument already has the name of the parameter (editor 2.2 or later).

## [1.0.0] - 2026-12-23

### Added
- **TypeScript and JavaScript language server for the Editor** (editor 2.1 or later, Node 20 or later): `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs` and `.cjs` files get completion of members and auto-imports, type and documentation on hover, the signature of the function while you write its arguments, go to definition (F12 or Ctrl/⌘+click, also into other files), references (Shift+F12), rename across the project (F2) and the type errors of the compiler while you type, next to the ESLint ones.
- **Always the project's own TypeScript**, looked up from the file's folder upwards (so monorepos work too): with TypeScript 7 or later the native language server that comes with it (`tsc --lsp --stdio`); up to TypeScript 6, [typescript-language-server](https://github.com/typescript-language-server/typescript-language-server) 5.3.0 (installed with the extension) on the project's `tsserver`. Without TypeScript in the project the editor says so in the status bar.
