# Changelog

All notable changes to the `ports` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `ports@<version>`.

## [Unreleased]

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.0] - 2026-12-26

### Changed
- The widget is native too (`widget.json`): `widget.js` is gone.
- The section is native (`ui.json`, drawn by Kelbo 3's native shell): the web page (`view.html`, `view.js`, `style.css`) is gone.

### Added
- `GET /projects/:id/ports`: the listening ports of a project's npm processes, lowest first, with the short name of the script (`ownerShort`), for the widget.
- `canStop` in each port of the list: a process of the user that is not Kelbo itself, the ones Stop works on.
- The answer of `/stop` says what the interface shows next, in `ui`: a toast with the port freed (`stopped.<via>`, with `forced` after a forced stop), or, when the port is still in use, the question to force it with the call to make (`confirm` and `then`), or after a forced stop the warning `stillListeningForced`; the list is reloaded. The decision moves from the page to the backend, for the native interface of Kelbo 3.
- Requires `kelbo3 >=3.0.0-alpha.8`.

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs`, executable `kelbo-ports`, downloaded by Kelbo 3 from the release of the tag): same routes, answers (JSON key order included), errors and MCP tool as 1.3.1, compared request by request with ports held by Kelbo itself, by an npm script, by a PM2 process, by a process that ignores SIGTERM and by any other process (list, stop, forced stop, every refusal). The npm, PM2 and tunnel links use the services of those extensions in Rust (`pm2` from its version for Kelbo 3). Kelbo 2 keeps installing 1.3.1.

## [1.3.1] - 2026-12-21

### Fixed
- Windows: stopping a process (`taskkill`) no longer opens a console window that flashes on screen when Kelbo runs without a console, as under PM2.

## [1.3.0] - 2026-11-09

### Changed
- **Follows the color theme** (Kelbo 2.26): port numbers in the dashboard widget use the core's theme variables instead of fixed colors, so they read well with *Kelbo Light*, *Kelbo Dim* or any other theme. Requires Kelbo 2.26 or later.

## [1.2.0] - 2026-11-06

### Changed
- **Lucide icons instead of emoji** (Kelbo 2.25): the tab, the buttons, menus, badges and the dashboard widget use the icons bundled in the Kelbo core, coloured like the text around them; the manifest `icon` is a Lucide name. Requires Kelbo 2.25 or later.

## [1.1.0] - 2026-11-01

### Added
- **Dashboard widget** (Kelbo 2.17): *Ports in use* of the project's npm processes, with stop; the npm owner of a port carries the project id (`owner.projectId`) when Kelbo gives it.

## [1.0.1] - 2026-10-28

### Changed
- Kelbo, the new name of DevDock: texts and MCP description say Kelbo; the owner type of Kelbo's own process is `kelbo` (was `devdock`) in the API and in the `ports_list` MCP tool; manifest field `"kelbo"` next to `"devdock"`.

## [1.0.0] - 2026-10-24

### Changed
- Moved out of DevDock, where it was a built-in extension up to 1.23: same features (listening TCP ports with their process, links to npm scripts, PM2 processes and SSH tunnels, stop and force stop, MCP tool `ports_list`).
- Requires DevDock 2.0 or later (`"devdock": "^2.0"`); install it from the DevDock Extensions panel (🧩) or with `npm run ext -- install ports`.
