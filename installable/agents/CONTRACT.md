# Opening an agent from another extension

What the `agents` extension offers to the other sections of Kelbo 3: a button in a section (the database, a table, the notes…) that opens a coding agent in the current project, with instructions for that section and the current context. Defined here, by `agents`, not by the core: it is there only when `agents` is installed and enabled (`ctx.hasExtension('agents')`).

```js
if (ctx.hasExtension('agents')) {
  const { openAgent } = await import('/ext/agents/addon.js');
  await openAgent(ctx, {
    project: 'shop',                 // id of the Kelbo project (required): the agent starts in its folder
    section: 'db-client',            // code of the section: its instructions can be rewritten per project
    sectionLabel: 'Database',        // optional: shown in the instructions dialog
    prompt: 'Work on the database "shop" through Kelbo\'s MCP tools (read only)…',  // default instructions
    context: { connection: 'shop', database: 'app', table: 'orders' },            // optional
    title: 'shop · orders',          // optional: the session is "<agent> · <title>" (default: the project)
    agent: 'ab12cd34',               // optional: this agent; otherwise the only one, or a menu to pick one
    anchor: button,                  // optional: where the menu to pick the agent opens
  });
}
```

- `ctx` is the caller's own frontend `ctx`; `openAgent` uses its `ui`, `apiFor`, `projects`.
- The agent opens in a panel on the right of the page, with the quick commands of the agent above the terminal, and buttons to edit the section's instructions for this project, start a new session, configure the agents and close the session. Opened again with the same project, section and agent, it goes back to the session already open.
- With no agent configured, it opens the configuration instead; it resolves to `null` then, otherwise to the session.
- Instructions: the ones the user wrote for this project and section (the Instructions button), otherwise `prompt`. After them comes the context: the project (name and folder), then each `context` entry on a line `- key: value` (up to 20 entries; keys of letters, digits, `_` and `-`; values on one line, up to 2000 characters). Nothing is written into the project's files.
- How the agent gets them depends on its type: Claude Code as additional instructions (`--append-system-prompt`), Codex as developer instructions (`-c developer_instructions=…`), Gemini CLI as the first message (`-i`), GitHub Copilot CLI as custom instructions (an `AGENTS.md` in a folder of this extension named in `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`), any other agent pasted as the first message without sending it. Kelbo's MCP server is configured for the agent (unless its configuration turns it off) in files of the `agents` extension: `--mcp-config` for Claude Code, `-c mcp_servers.kelbo…` for Codex, `GEMINI_CLI_SYSTEM_DEFAULTS_PATH` for Gemini CLI, `--additional-mcp-config @<file>` for Copilot CLI. No token is in them: the stdio bridge `kelbo mcp` reads it at each request.
- The section code is `[a-z0-9:_-]`, starting with a letter, up to 60 characters: use the extension's code, with `:something` for a part of it (`db-client:table`).

The HTTP routes behind it (`/api/ext/agents/…`) are for this extension's own page code: `GET`/`PUT /agents`, `GET /prompts?project=`, `PUT /prompts { project, section, prompt }`, `POST /start { agent, project, section?, prompt?, context?, title?, cols?, rows? }` → `{ session, input, mcp, conversation, resumed }`, `GET /history?project=` → `{ conversations: [{ agent, profile, id, title, updated, section, session }] }` (the previous conversations of the project, read from the agents' own files), `POST /resume { agent, project, id, section?, title?, cols?, rows? }` (same answer as `/start`), `POST /closed { session }` (closed by the user: not reopened after a restart). The sessions are those of the `terminal` extension (`TERMINAL.md` there), tagged `agents:<agent id>` or `agents:<agent id>:<section>`.

The Database section (`db-client`) does not call `openAgent` itself: `agents` is an add-on of it (points `database-menu`, `table-menu` and, from db-client 1.5, `connection-actions`) and uses `openAgent` with section `db-client`, the project of the connection and the context `connection`, `engine`, `database`, `table` or `view`, `readOnly`.

## Conversations and restarts

agents keeps a small register (`agents.sqlite` in its data folder) of the sessions it opens: agent, project, section, tag, instructions and the id of the agent's own conversation. Claude Code gets the id from Kelbo (`--session-id`); for Codex, Gemini CLI and Copilot CLI it is read from the agent's files after the start (the first new conversation in the project folder; none is ever guessed). After a restart of Kelbo the sessions that were open are opened again, with the same tag, resuming the conversation (`--resume <id>`, for Codex `resume <id>`); the "other" type is not reopened. A session closed by the user, or ended, is not reopened. This needs terminal 4.1 or later (services `sessions` and `closeSession`).

The list of previous conversations is read from the agents' own files (the id, the folder and, as title, the summary or the first message of the user), for the types Claude Code, Codex, Gemini CLI and Copilot CLI; nothing is written there.
