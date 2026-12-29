# Changelog

All notable changes to the `pm2` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `pm2@<version>`.

## [Unreleased]

## [3.1.1] - 2026-12-29

### Fixed

- The lines of the streams (SSE) reach Kelbo without waiting for its answer, with Kelbo 3.0.0-beta.3 or later: the handler that writes them is no longer held by every line (with the terminal, the input and the opening of the streams could wait seconds while an agent redraws the screen). With older versions of Kelbo as before.

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.0] - 2026-12-26

### Changed
- The section is native (`ui.json`, drawn by Kelbo 3's native shell): the web page (`view.html`, `sidebar.html`, `view.js`, `style.css`) is gone. The logs open in a window that reloads the last 200 lines every two seconds instead of the output drawer with the stream; the stream (`GET /logs`) stays for other clients.

### Added
- `GET /view?lang=`: the processes with what the section shows (status tone, CPU and memory as text, restarts) and the counts by status; `installed: false` when pm2 is not on the PATH.
- `GET /logs-text?name=`: the last lines of the logs of a process, or of all of them without `name`.
- The answer of `POST /action` says what the interface shows next, in `ui`: the message and the list to reload.
- Requires `kelbo3 >=3.0.0-alpha.8`.

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs`, executable `kelbo-pm2`, downloaded by Kelbo 3 from the release of the tag): same routes, answers (JSON key order included), errors, log stream, MCP tools and services for `ports` as 1.1.2, compared request by request with a fake `pm2` (list, every action and refusal, starting a project's npm script, logs with their limits). Kelbo 2 keeps installing 1.1.2.

## [1.1.2] - 2026-12-21

### Fixed
- Windows: `pm2` is a `.cmd` file that Node does not start without a shell, so the list, the actions and the logs did not work. With Kelbo 2.51 or later the extension runs PM2's script with Node directly, and starts the scripts of a project under PM2 through `npm-cli.js` (PM2 can't start `npm.cmd`). Nothing changes on macOS and Linux, or with an older Kelbo.

## [1.1.1] - 2026-12-21

### Fixed
- Windows: `pm2` commands (process list, start/stop/restart, logs) no longer open a console window that flashes on screen when Kelbo runs without a console, as under PM2.

## [1.1.0] - 2026-11-06

### Changed
- **Lucide icons instead of emoji** (Kelbo 2.25): the tab, the buttons, menus, badges and the dashboard widget use the icons bundled in the Kelbo core, coloured like the text around them; the manifest `icon` is a Lucide name. Requires Kelbo 2.25 or later.

### Changed
- Manifest field `"kelbo"` (the new name of DevDock) next to `"devdock"`, with the same range.

## [1.0.0] - 2026-10-24

### Changed
- Moved out of DevDock, where it was a built-in extension up to 1.23: same features (PM2 process list, start/stop/restart/delete, streaming logs, npm scripts started under PM2 from the NPM section, MCP tools `pm2_list` and `pm2_logs`).
- Requires DevDock 2.0 or later (`"devdock": "^2.0"`); install it from the DevDock Extensions panel (🧩) or with `npm run ext -- install pm2`.
