# Terminal sessions for other extensions

What `terminal` (4.0.0 and later) offers to another extension that wants to run an interactive program in a terminal and show it, as the `agents` extension does. The extension lists `{ "code": "terminal", "required": true }` (or `false`, checking `ctx.require('terminal')`) in its `dependencies`.

## Backend: the service `openSession`

`ctx.require('terminal').openSession(options)` in JavaScript, `ctx.service_call("terminal", "openSession", &[options])` in Rust. It starts a program in a new pseudo-terminal and returns the session, with the same fields as `GET /sessions` (`id`, `title`, `tag`, `projectId`, `shell`, `cwd`, `pid`, `cols`, `rows`, `exited`, …).

| Option | |
| --- | --- |
| `argv` | required: the program and its arguments, 1 to 64 strings (256 KB in all). The first is a command on one line; the others are passed as they are, with quotes, `$` and line breaks, never parsed by a shell. |
| `env` | optional: up to 32 more environment variables (`NAME: value`, shell names, 32 KB each). `PATH`, `PATHEXT`, `COMSPEC`, `SHELL`, `HOME`, `USERPROFILE`, `LD_*` and `DYLD_*` are refused. |
| `projectId` | optional: the program starts in the project's folder (otherwise in the home folder). |
| `title` | optional: up to 80 characters, shown in the Terminal panel. |
| `tag` | optional: up to 60 characters among `a-z 0-9 : _ -`; use `<your code>:<something>` so that you can find your sessions again with `GET /sessions`. The terminal in the editor shows only sessions without a tag or tagged `shell`. |
| `shell`, `cols`, `rows` | optional, as for `POST /sessions`. |

On Linux and macOS the program is started by the user's login shell (`-l -c 'exec "$0" "$@"'`, `exec $argv` for fish), so it finds the commands and the environment the user has in their own terminal; on Windows it is started directly. When the program ends the session ends (`exit` event); it stays in the list until it is closed. `command` is refused here: it is only for `POST /sessions`, where it is typed into a shell.

Values are checked and a wrong one is an error `terminal.exec_invalid` (400). `POST /sessions` from the page never takes `argv` or `env`.


## Backend: the services `sessions` and `closeSession` (4.1.0 and later)

`sessions()` returns the open sessions, as `GET /sessions` (ended ones too, until they are closed). `closeSession(id)` ends a session; one that is not there any more is not an error. `agents` uses them to know which agents are still open and to reopen them after a restart of Kelbo.

## Frontend: `attachSession`

```js
const { attachSession } = await import('/ext/terminal/addon.js');
const s = await attachSession({
  api: ctx.apiFor('terminal'),   // the terminal's routes
  info,                          // the session returned by openSession (or GET /sessions)
  el,                            // the element that holds the terminal (positioned, with a size)
  fontSize: 13,                  // optional
  exitedText: code => '…',       // optional: text written when the program ends
  onInfo: s => {}, onExit: s => {}, onGone: s => {},   // optional
});
s.write('text');   // typed into the program (queued, in order)
s.fit(); s.focus(); s.setTheme();   // after a resize, to focus, after a theme change
s.close();         // ends the session in the terminal's backend
s.dispose();       // only detaches this view; the session goes on
```

It loads xterm.js from the terminal's backend, follows the theme colours, resizes the pseudo-terminal when `fit()` changes the size, and copies and pastes with Ctrl+Shift+C / Ctrl+Shift+V. `s.info` is kept up to date; `onGone` runs when the session has been closed (by anyone).
