# Language servers in the Editor

The Editor talks the [Language Server Protocol](https://microsoft.github.io/language-server-protocol/) with servers that **other extensions provide**: the editor has the client (processes, protocol, the features in CodeMirror), a provider only says which files it handles and how to start its server. So a language is added or removed by installing an extension, and the editor stays the same.

Official providers: [`lsp-typescript`](../lsp-typescript) (TypeScript and JavaScript), [`lsp-php`](../lsp-php) (PHP, Intelephense), [`lsp-angular`](../lsp-angular) (Angular templates, next to TypeScript).

## What the user gets

For a file handled by a running server (status bar chip with the server name):

| Feature | How |
|---|---|
| Completion from the server (members, auto-imports with their `import`) | while typing, Ctrl+Space |
| Type and documentation | hover |
| Signature of the function, current parameter in bold | while writing the arguments, Ctrl/⌘+Shift+Space; Esc closes it |
| Go to definition (also in other files of the project) | F12, Ctrl/⌘+click |
| References, with the text of each line | Shift+F12 |
| Rename across the project; the files open in tabs, to review and save | F2 |
| Parameter names (and types, if the server gives them) next to the code | inlay hints of the visible part; context menu to hide them |
| Outline of the file (classes, functions, methods, properties…), the symbol under the cursor marked | Outline section at the bottom of the sidebar; without a server it comes from the syntax tree |
| Problems of the server, next to ESLint's | wavy underline, margin, status bar, Ctrl/⌘+Shift+M |
| Quick fixes and refactorings of the server (add import, extract function, organize imports…), next to the ESLint fixes | Ctrl/⌘+., the action in the problem tooltip, context menu |

The same commands are in the context menu of the code. Clicking the chip shows the state of each server (with the reason when it is not available or it failed) and restarts it. Results outside the project (for example a `.d.ts` in the TypeScript installation) are listed but not opened.

## The `language-server` capability

```json
"provides": [{ "capability": "language-server", "id": "typescript", "title": "TypeScript", "handler": "typescript" }]
```

```js
// server.js of the provider
module.exports = ctx => ({
  providers: {
    typescript: {
      extensions: ['.ts', '.tsx', '.js'],          // lowercase, with the dot
      languageId: file => 'typescript',            // optional: LSP languageId of an absolute path
      start({ root, file, project }) {             // may be async
        return { command: process.execPath, args: ['/abs/path/server.js', '--stdio'] };
      },
    },
  },
});
```

- **`extensions`**: the files the server handles. Every provider whose list contains the file's extension is used, each with its own server (for example a language server and a linter server on the same file).
- **`languageId(file)`**: optional; without it the editor sends a generic id.
- **`applies({ root, file })`**: optional; `false` when the provider is not for this project (for example Angular in a project without `angular.json`). Then the file does not count as handled by it: no server, no *unavailable* chip. It is called often (every file read), so it must be quick and synchronous.
- **`start({ root, file, project })`**: called when the first file of the project with one of those extensions is opened. `root` is the project folder (also the server's working folder and its `rootUri`), `file` the absolute path of that file (for example to find the project's own tools from the file's folder up), `project` the project id. It returns:
  - `{ command, args?, env?, initializationOptions?, settings? }`: `command` is an **absolute path** to an existing executable (`process.execPath` for a Node server), `args` strings, `env` added to the environment, `initializationOptions` sent in `initialize`, `settings` the configuration (sent with `workspace/didChangeConfiguration` and used to answer `workspace/configuration` by section);
  - `{ unavailable: ctx.error(404, 'name', params) }` when the server cannot run for this project (the tool is not installed, for example): the reason is shown translated in the status bar, from the provider's `errors.<name>`. It is asked again after 30 seconds.
- The server speaks LSP on **stdin/stdout** (`Content-Length` framing). One server per project and provider; it gets the open documents (full text at every change, also before saving), it is stopped after 15 minutes without open files, and after 3 crashes in 3 minutes it stays stopped until the user restarts it.
- Messages of the server for the user (`window/showMessage`, `window/showMessageRequest`) are shown as notifications in the editor, with the name of the server (the same message at most once in 30 seconds; requests are answered without a choice); errors and warnings also go to the server's log.
- Long work of the server (`$/progress` after `window/workDoneProgress/create`, and Intelephense's `indexingStarted` / `indexingEnded`) is shown on its chip in the status bar: spinner, percentage and, in the tooltip, the title and message of the server.
- **More servers on the same file** (Angular and TypeScript in a component's `.ts`): completion, hover, definitions and references are merged without duplicates; signature help and the outline come from the first server that answers; rename uses the server that proposes the most edits (Angular's includes the templates).
- Angular's `angular/projectLoadingStart` / `angular/projectLoadingFinish` are shown on its chip like the other long work.
- Diagnostics: both `textDocument/publishDiagnostics` and pull diagnostics (`textDocument/diagnostic`, as TypeScript 7 does) are supported.
- The client accepts only the requests it uses (completion and resolve, hover, signature help, definition, type definition, references, prepare rename, rename, inlay hints, document symbols — both the tree and the flat form, code actions and their resolve, execute command); positions are UTF-16 as in LSP.
- **Code actions**: the context of the request carries the server's own diagnostics on the lines of the selection. An action with an `edit` is applied in the tabs; an action with a `command` runs `workspace/executeCommand`, allowed only for the commands the server declares (`executeCommandProvider.commands`) or that it proposed in an action, one at a time per server; the edits it sends back with `workspace/applyEdit` are applied the same way. Edits that create, rename or delete files are refused (the action says it cannot be applied).
- The routes are behind the master password like the rest of the editor; `ctx.providers()` is read at every start, so a provider that is switched off is not used for new servers.
