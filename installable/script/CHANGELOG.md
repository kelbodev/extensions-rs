# Changelog

All notable changes to the `script` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `script@<version>`.

## [Unreleased]

## [3.2.1] - 2026-12-31

### Fixed
- A script that ended before its start was recorded (a very short one, on a busy machine) stayed "running" for ever, with no exit code, and its output stream never ended: its exit was overwritten by the start.

## [3.2.0] - 2026-12-31

### Changed
- Requests and streams go on the page's WebSocket (`"transport": { "ws": true }`, Kelbo 3.0.0-beta.5): about three times faster than a request each, and they no longer take the browser's connections. With an older Kelbo, or when the WebSocket cannot be opened, they go over HTTP as before.

## [3.1.1] - 2026-12-29

### Fixed

- The lines of the streams (SSE) reach Kelbo without waiting for its answer, with Kelbo 3.0.0-beta.3 or later: the handler that writes them is no longer held by every line (with the terminal, the input and the opening of the streams could wait seconds while an agent redraws the screen). With older versions of Kelbo as before.

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.0] - 2026-12-26

### Added
- `GET /processes/:id/log-text`: the last lines of a process's output as text, with its state.
- `call` service: the process routes (`listProcesses`, `processLogText`, `run`, `restartProcess`, `stopProcess`) for Monitor, with the same checks.

### Changed
- Native section of Kelbo 3 (`ui.json`) in place of the web page (`view.html`, `view.js`, `sidebar.html`, `style.css` removed): projects with script folders in the sidebar, scripts grouped by folder with their runner, prescript badge, copies, state dot and uptime; run, run with arguments, copies (create, edit, duplicate, delete), prescripts of a script or of the project, stop, restart, dismiss. Starting a script opens its output in a window (last lines, refreshed every second) with restart, stop or run again. Encrypted prescripts with the vault locked ask for the master password (core `vault` action). Routes `GET /native/projects`, `GET /native/view`, `POST /native/:op`.
- Reduced for now: no header pills for the running scripts, the arguments typed last are not remembered, the output window polls instead of streaming. Needs Kelbo 3.0.0-alpha.8 (core `vault` action).

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs`, executable `kelbo-script`, downloaded by Kelbo 3 from the release of the tag): same routes, answers (JSON key order included), errors, `scriptPrescripts` and `scriptVariants` sections (validation, merge on import, re-encryption on a master password change, reset), `processes` event, `processes` service, MCP tools and `scripts` trait detection as 1.7.0, compared request by request (script discovery and ordering, runners, every invalid request, runs with arguments, prescripts with the vault unlocked and locked, copies, output streams with `Last-Event-ID`, restart, stop). Scripts in JavaScript and TypeScript run with the `node` of the PATH (in Kelbo 2 the one running Kelbo). Kelbo 2 keeps installing 1.7.0.

## [1.7.0] - 2026-12-24

### Changed
- **No more polling** with Kelbo 2.59 or later: the section, the badge and the list of processes change when the server says a script started, ended or was stopped (also from the MCP tools or another page), instead of asking every 5 seconds; with nothing running the page sends no requests. The output of a script is streamed as it arrives instead of being looked up every 100 ms. With an older Kelbo the section still checks every 5 seconds.

## [1.6.3] - 2026-12-22

### Fixed
- `.sh` scripts (macOS, Linux) are started by the user's default shell (`$SHELL`: bash, zsh or sh; otherwise bash), as a login shell, like from their terminal, instead of always by bash: the profile is loaded, so `ssh-agent`, SSH settings, `PATH` and the variables of the terminal are there also when Kelbo runs under PM2; an executable script is run by the shell as `./script.sh` would be, so its `#!` line counts, and one that isn't executable is read by the shell (`zsh script.sh`). `.bash` files still run with bash, and on Windows `.sh` files too (Git Bash).

## [1.6.2] - 2026-12-21

### Fixed
- **Output that reconnects** (Kelbo 2.52 or later): when the connection to Kelbo drops for a moment (computer asleep, network change, antivirus or proxy closing idle connections), the output of a script no longer stops with *connection lost*: the browser reconnects and the output continues from the last line received, without duplicates. With an older Kelbo the output behaves as before.

## [1.6.1] - 2026-12-21

### Fixed
- Windows: stopping a script (`taskkill`) no longer opens a console window that flashes on screen when Kelbo runs without a console, as under PM2.

## [1.6.0] - 2026-12-18

### Added
- **Buttons in the output header** (Kelbo 2.49 or later): **Restart** and **Stop** while the script shown runs, **Start** once it has ended or been stopped — with the same arguments, or as the same copy. With an older Kelbo the output panel stays as before.

## [1.5.0] - 2026-12-18

### Added
- **Script copies**: the ⧉ button of a script makes a copy with its own name and, if wanted, fixed arguments (e.g. *Publish dry run* = `deploy/publish-production.sh --dry-run`). Copies sit under their script, run with their arguments, can be edited, duplicated and deleted, and have their own status and output; the script's prescript applies to them too. They are saved in the configuration (section `scriptVariants`, in plain text — secrets belong in the encrypted prescript), with an export checkbox *Script copies*, and listed among the data linked to a project. MCP: `script_list` returns them as `variants`, `script_run` takes `variant`.
- **fish scripts**: `.fish` files run with `fish` (which loads `config.fish`), shown disabled when fish is not installed.
- **More script folders**: `deploy`, `deployment`, `ops`, `ci`.
- **Scripts in the project root** (`./`, no subfolders): shell scripts (`.sh`, `.bash`, `.zsh`, `.fish`, `.ps1`; `.bat`/`.cmd` on Windows) and executable files with a `#!` line; configuration files such as `vite.config.ts` are not listed. A project with scripts only in its root gets the *Scripts* trait from 📁 Projects.

## [1.4.0] - 2026-11-09

### Changed
- **Follows the color theme** (Kelbo 2.26): the TypeScript/Node badge and the text of the Run button use the core's theme variables instead of fixed colors, so they read well with *Kelbo Light*, *Kelbo Dim* or any other theme. Requires Kelbo 2.26 or later.

## [1.3.0] - 2026-11-06

### Changed
- **Lucide icons instead of emoji** (Kelbo 2.25): the tab, the buttons, menus, badges and the dashboard widget use the icons bundled in the Kelbo core, coloured like the text around them; the manifest `icon` is a Lucide name. Requires Kelbo 2.25 or later.

## [1.2.0] - 2026-11-02

### Added
- **Prescripts in fish** when it is the user's shell (`$SHELL`): run with `fish -c`, which also loads `config.fish` (nvm.fish, fnm…); the script starts when the prescript's last command succeeds (fish has no `set -e`: chain with `and`), its arguments reach fish as `$argv`.

## [1.1.0] - 2026-11-02

### Added
- **Prescript**: shell commands run before a script (`$_` on its row) or before every script of the project (**$_ Prescript** in the header; a script's own prescript replaces the project's). They run in the same shell as the script — the user's bash or zsh on macOS and Linux, `cmd` on Windows — in the project folder, so exported variables, `nvm use` or `cd` apply to the script too; if a command fails the script doesn't start. The script and its arguments reach the shell as `"$@"`, never inside the command text. Rows show which prescript applies.
- **Prescripts encrypted with the master password**, since they can hold tokens: `config.json` (section `scriptPrescripts`) keeps one vault box per project, re-encrypted when the master password changes, lost on a vault reset; *Script prescripts* export checkbox (with the vault). With the vault locked the rows show 🔒 and running a script of a project with prescripts asks for the master password. The prescript text never goes into the output (it shows `(prescript) &&`) nor into the MCP tools.
- The 📁 Projects panel lists a project's prescripts before it is removed.

### Fixed
- **Projects with a scripts folder but no runnable script** got the *Scripts* trait: with Kelbo 2.19 the extension confirms the trait only when the folder holds a script that can run on this computer (`detect`); Kelbo 2.18 still uses the folder alone.

## [1.0.0] - 2026-11-02

### Added
- **Scripts section**: the projects with a scripts folder — `bin`, `script`, `scripts`, `local-scripts`, `local_scripts`, `dev-scripts`, `tools`, `tasks`, `.scripts` (project trait `scripts`, Kelbo 2.18) — and their scripts, grouped by folder (two levels deep), with filter.
- **Interpreter by file type and operating system**: `.js`/`.mjs`/`.cjs` with Kelbo's Node; `.ts`/`.mts`/`.cts` with the project's `tsx` when installed, otherwise Node with the types stripped; `.sh`/`.bash` with bash, `.zsh` with zsh; `.ps1` with PowerShell (`pwsh` on macOS/Linux); `.bat`/`.cmd` on Windows only; files without extension through their `#!` line (macOS/Linux). Files that can't run on this system are not listed; those whose interpreter is missing are shown disabled with the reason.
- **Run like npm scripts**: tracked processes in their own process group, started in the project folder; output live in the bottom panel; stop (the whole process tree), restart with the same arguments, remove from the list once exited; header pills for the running ones and a badge on the tab.
- **Arguments**: ▶… runs a script with arguments (quotes for arguments with spaces), remembered per script in the browser; they are passed as they are, without a shell.
- Only scripts found in the scripts folders can run, and a symbolic link pointing outside the project is refused.
- MCP tools: `script_list`, `script_processes`, `script_output` (read-only), `script_run`, `script_stop`.
