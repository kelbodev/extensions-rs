# Changelog

All notable changes to the `calculator` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `calculator@<version>`.

## [Unreleased]

## [2.1.0] - 2026-12-27

### Changed

- Back to the web interface of 1.1.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [2.0.0] - 2026-12-26

### Changed
- **Kelbo 3 only, native section.** The calculation moves to a backend in Rust (`src/main.rs`, executable `kelbo-calculator`) with the same rules and errors as 1.1.0 (now `errors.*` of the catalog), and the interface is a native section of the right bar (`ui.json`): the expression with its result while typing (decimal, hexadecimal, binary grouped by four, each with its copy button), the keys, `=` that puts the result in the history (kept in the extension's data folder instead of the browser), the history to reuse. Routes: `GET /eval?expr=`, `POST /key`, `GET /history`, `DELETE /history`. `view.js` and `style.css` are gone; the floating window, the quick tool registered in the core and the action on numbers of the other sections have no native counterpart yet. Kelbo 2 keeps installing 1.1.0.
- Requires `kelbo3 >=3.0.0-alpha.8`.

## [1.1.0] - 2026-12-22

### Changed
- An **add-on of the core** (Kelbo 2.54): no section of its own any more. The calculator button in the right bar (or wherever the extension is moved) opens and closes the floating window, like the button in the outputs; the Extensions panel tags it as *add-on*.
- The result is shown on three lines, **decimal**, **hex** and **binary** (grouped by four digits), each with its own copy button, instead of one line that wrapped; hex and binary for every integer, 0 and 1 included.

## [1.0.0] - 2026-12-22

### Added
- **Calculator** in the right bar (it can be moved to a tab or the header) and in a **floating window** that stays above the page without blocking it: it can be dragged by its title bar (the position is remembered in this browser) and closed with ✕ or Esc.
- **Quick tool** (Kelbo 2.53): a calculator button in the header of every output drawer and in the Database toolbar opens and closes the floating window.
- **Numbers to the calculator**: a click on a number in an output (`12ms`, `42`, `3.5%`; not versions, addresses, dates or times) adds it to the expression, with a `+` after a number, and opens the window; in the Database, right-click a numeric cell of a table or a query result.
- Expressions with `+ − × ÷`, `%` (remainder), `^` (power), parentheses, `sqrt abs round floor ceil ln log sin cos tan`, `pi` and `e`, numbers written as `0x…` and `0b…`; the result while typing, its hex and binary for integers, copy, `ans` for the last result, and the **history** of the last 50 calculations (in this browser), a click to reuse one. No `eval`: a small parser of its own.
