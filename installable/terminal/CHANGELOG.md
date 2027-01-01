# Changelog

All notable changes to the `terminal` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `terminal@<version>`.

## [Unreleased]

## [4.1.0] - 2027-01-01

### Added
- Services `sessions` and `closeSession` for other extensions (TERMINAL.md): the open sessions and closing one from the backend. Agents uses them to reopen the agents after a restart of Kelbo.

## [4.0.1] - 2027-01-01

### Fixed
- A second scrollbar next to the terminal's own: the containers around the terminal cut what spills over instead of scrolling.

## [4.0.0] - 2027-01-01

### Removed
- **Breaking**: the agents are gone from the terminal, moved to the new `agents` extension: the routes `GET`/`PUT /agents`, the config section `terminalAgents` and its export checkbox, the agent pane of the editor with its quick commands, and the file reference sent from the code. Agents configured here are not carried over.

### Added
- Service `openSession` for other extensions (`TERMINAL.md`): a program started in a new terminal with its arguments and extra environment as they are, with no shell parsing in between (on Linux and macOS through the login shell, with `exec`), in a project's folder, with a title and a tag. Values are checked (`terminal.exec_invalid`): at most 64 arguments, the first a one-line command, no `PATH`, `HOME`, `SHELL`, `LD_*` or `DYLD_*` among the variables.
- `attachSession` in `addon.js`: a session shown in an element of another extension's page (xterm.js, theme, input in order, resize, copy and paste), used with `ctx.apiFor('terminal')`.

### Changed
- The terminal in the editor shows only shells: sessions opened by other extensions, with their tag, are left to them.

## [3.4.0] - 2026-12-31

### Changed
- Requests and streams go on the page's WebSocket (`"transport": { "ws": true }`, Kelbo 3.0.0-beta.5): about three times faster than a request each, and they no longer take the browser's connections. With an older Kelbo, or when the WebSocket cannot be opened, they go over HTTP as before.

## [3.3.2] - 2026-12-30

### Fixed
- Input to a terminal goes through a queue written by a thread of its own, as node-pty does: when the program is not reading (a busy agent, a long paste; the pty input buffer of macOS is about 1 KB) the request no longer waits, holding one of the browser's connections.

## [3.3.1] - 2026-12-29

### Fixed

- The lines of the streams (SSE) reach Kelbo without waiting for its answer, with Kelbo 3.0.0-beta.3 or later: the handler that writes them is no longer held by every line (with the terminal, the input and the opening of the streams could wait seconds while an agent redraws the screen). With older versions of Kelbo as before.

## [3.3.0] - 2026-12-29

### Added

- Quick commands for the agents, above the agent's terminal in the editor: keys sent at once (mode switch, interrupt) and commands written and sent (Alt+click: written without sending), with defaults for Claude Code, Codex CLI and Gemini CLI recognized from the agent's command. Each agent's list can be changed in the agents' configuration (`commands`, validated: keys from a fixed list, one-line texts).

## [3.2.0] - 2026-12-28

### Changed

- In the editor the agents have their own pane on the right of the code (editor 4.2.0 or later; with older versions under the code as before), the shells stay in the pane under the code.

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.0] - 2026-12-26

### Changed
- **Native interface (Kelbo 3).** The sidebar is native (`ui.json`): Home and the projects, each with the count of its open terminals (route `GET /native/sidebar`), and the projects button; clicking one opens a terminal there. The terminals, tabs, agents and everything else stay as they were, in a web block that mounts `view.js` (`frontend.web`). `sidebar.html` is gone and `style.css` is now `view.css`.
- Requires `kelbo3 >=3.0.0-alpha.8`.

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs`, executable `kelbo-terminal`, downloaded by Kelbo 3 from the release of the tag): shells run in a pseudo-terminal through `portable-pty` instead of `@lydell/node-pty`, with the same routes, answers (JSON key order included), errors, `terminalAgents` section, output kept for reconnecting pages and 8 ms output batching as 1.2.0, compared request by request. xterm.js 6.0.0 and its fit add-on are now files of the extension (`vendor/`, with xterm.js's licence) instead of npm dependencies, so the extension has no `package.json`; `GET /vendor/:file` is a download route serving them. Kelbo 2 keeps installing 1.2.0. The page and the editor add-on do not change.

## [1.2.0] - 2026-12-23

### Added
- **Terminal in the Editor** (optional add-on of `editor` 2.16 or later): *Terminal* in the editor's status bar opens the shell of the project under the code (again: hides it); the pane lists the terminals of the project, opens new ones and goes to the Terminal section. They are the same sessions as in the Terminal section.
- **Agents**: commands chosen by the user — a name and a command, typed into the shell of the project as the user would type them, with the PATH, aliases and login of their shell; the program itself is installed separately. *Agent* in the status bar starts it or goes back to its session; with several agents a menu. From the code menu, *File reference* / *Line reference* types the reference to the file or to the selected lines into the agent **without sending it**, in the format set for that agent (`{path}`, `{line}`, `{start}`, `{end}`; `@{path}` and `@{path}#{start}-{end}` by default). Agents are saved in the `terminalAgents` section of `config.json` and have their own box in Export / Import.
- Sessions can be opened with a `title` and a `tag` (`POST /sessions`).

### Changed
- Requires Kelbo 2.45 or later (add-on of more than one extension).

## [1.1.1] - 2026-11-16

### Fixed
- **Run in shell** starts the tunnels linked to the project first, as **Run** of the NPM section does (NPM ≥ 1.2); a tunnel that does not start is reported and the script runs anyway.

## [1.1.0] - 2026-11-15

### Added
- **Run in shell** on every script of the NPM section (`npm install` too): opens a terminal in the project folder and runs `npm run <script>` there, where you can answer prompts, stop it with Ctrl+C and run it again with ↑. The Terminal is an *optional add-on* of NPM (Kelbo ≥ 2.39, NPM ≥ 1.1): without the NPM section it works as before, only the button is missing.

## [1.0.1] - 2026-11-15

### Fixed
- "Home folder" in the sidebar answered "Unknown project" instead of opening a terminal in the home folder.

## [1.0.0] - 2026-11-15

### Added
- **Integrated terminal**: real shells in a pseudo-terminal (`@lydell/node-pty`, the node-pty of VS Code with binaries already built for macOS, Linux and Windows on x64 and arm64: nothing to compile) shown with xterm.js — colours, cursor, full-screen programs (`vim`, `htop`, `top`), mouse and resizing that follows the panel.
- A terminal in the folder of a project from the sidebar (or in the home folder), several sessions in tabs, renamed with a double click; the shell is chosen among those installed (the user's shell first: zsh, bash, fish, PowerShell, cmd, Git Bash).
- Sessions keep running while Kelbo runs: reloading the page, or opening another window, reconnects to them with their recent output. They are listed among what stops when Kelbo restarts for an update.
- Colours from the Kelbo theme (`--terminal-*` and `--ansi-*`), followed when the theme changes; text size remembered; Ctrl+Shift+C / Ctrl+Shift+V to copy and paste on Linux and Windows.
- Other extensions can open a terminal with `ctx.open('terminal', { project, command })`: a shell in the project that runs the command as soon as it is ready.
- xterm.js is served by the extension itself (no CDN), so the terminal works offline too.
