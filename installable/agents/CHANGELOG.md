# Changelog

All notable changes to the `agents` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `agents@<version>`.

## [Unreleased]

## [1.5.2] - 2027-01-02

### Changed
- The header of the agent's side panel is as tall as the section's tab bar (33px).

## [1.5.1] - 2027-01-02

### Fixed
- The agent's side panel stays inside the section that opens it (for example Database), under the section tabs, and is hidden with it when another section is shown; before it covered the tabs.

## [1.5.0] - 2027-01-01

### Added
- Agents are reopened after a restart of Kelbo, each on its own conversation and in the same section: agents keeps a register (SQLite) of the sessions it opens with the id of the agent's conversation (Claude Code `--session-id`, then `--resume`; for Codex, Gemini CLI and Copilot CLI the id is read from their files). Sessions closed by the user are not reopened. Needs terminal 4.1.
- "Open agents" in the side panel and "Previous conversations" in the editor's agent menu list the previous conversations of the project, read from the agents' own files, with their summary or first message as title; choosing one resumes it.

### Changed
- Closing a running agent asks in Kelbo's dialog instead of the browser's.

## [1.4.0] - 2027-01-01

### Changed
- The header button opens the configuration in Kelbo's dialog instead of a page (`frontend.panel: false`); the open sessions stay in the side panel and in the sections' panes.
- In the configuration the type is on a line of its own, so the command field is wider, and the dialog is wide. Choosing a type fills the name and the command when they are empty (for example Codex, `codex`).

### Added
- A list of the open agents in the side panel (the one of the Database and of the other sections): every agent session opened outside the editor, ended ones too until closed, to show again. The editor keeps its own list in its pane.
- In the Database section, an "Ask the agent" button in the header of the connection shown, with the database of the tab (db-client 1.5.0, point `connection-actions`); the right-click menus of databases and tables keep it too.

## [1.3.1] - 2027-01-01

### Fixed
- A second scrollbar next to the terminal's own: the containers around the terminal cut what spills over instead of scrolling.

## [1.3.0] - 2027-01-01

### Added
- A button in the header (icon `sparkles`, distinct from the MCP server's) with the agents page: the configuration, for every section that uses agents, and the open sessions, to show in the side panel or close.
- A warning in the configuration when the installed Terminal has no sessions for agents (before 4.0.0): its old Agent button saved agents in the terminal, not here.

### Fixed
- Saving agents could show "Agents saved" and then lose them: the list is now shared by every copy of the add-on in the page and the dialog always starts from the agents on the server, so saving never drops the ones not loaded yet. The dialog's fields are looked up in Kelbo's dialog, not anywhere in the page.

## [1.2.0] - 2027-01-01

### Added
- Type GitHub Copilot CLI (`copilot`, also `npx @github/copilot`): Kelbo's MCP server with `--additional-mcp-config @<file>` (added to the user's servers), the instructions as custom instructions, in an `AGENTS.md` of a folder of this extension passed in `COPILOT_CUSTOM_INSTRUCTIONS_DIRS` (the latest 32 are kept); its own quick commands.

## [1.1.0] - 2027-01-01

### Added
- Add-on of the Database section (optional, `db-client` ≥ 1.1): **Ask the agent** in the menu of a database and of a table or view opens the agent in the project of the connection (or in one picked from a menu, when the connection has none), with instructions for the database (Kelbo's MCP tools, which only read) and the connection, database and table in the context. The instructions can be rewritten per project from the agent's panel.

## [1.0.0] - 2027-01-01

### Added
- First version, Kelbo 3 only (an executable in Rust; needs Kelbo 3.0.0-beta.10 and `terminal` 4.0.0). The agents moved out of the terminal: they are configured here (name, command, type, Kelbo's MCP server on or off, file reference, quick commands) and exported with their own checkbox. Agents configured in the terminal before are not carried over.
- An agent runs in a terminal of the `terminal` extension (its service `openSession`), in the project's folder, started from the user's login shell with its arguments as they are: the command is split like a shell does (quotes, `NAME=value` at the start for variables) and never parsed again.
- Types: Claude Code, Codex, Gemini CLI and any other, proposed from the command. The type says how the instructions and Kelbo's MCP server reach the agent: Claude Code `--append-system-prompt` and `--mcp-config`, Codex `-c developer_instructions=…` and `-c mcp_servers.kelbo…`, Gemini CLI `-i` and `GEMINI_CLI_SYSTEM_DEFAULTS_PATH`, the others the instructions pasted as the first message. The MCP configuration is in files of this extension (the stdio bridge `kelbo mcp`, no token), never in the agent's own settings or in the project.
- Other sections open an agent with their instructions and context (`CONTRACT.md`): a panel on the right of the page with the agent's terminal, its quick commands, and the section's instructions, which can be rewritten for each project.
- Add-on of the editor (optional): the agent pane on the right of the code, the agent button in the status bar, the file and line reference sent from the code menu, instructions for the editor per project; the quick commands above the terminal (keys sent at once, texts typed and sent, Alt+click types without sending; each type has its own defaults).
