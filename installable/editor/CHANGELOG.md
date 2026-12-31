# Changelog

All notable changes to the `editor` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `editor@<version>`.

## [Unreleased]

## [4.3.0] - 2026-12-31

### Changed
- Requests and streams go on the page's WebSocket (`"transport": { "ws": true }`, Kelbo 3.0.0-beta.5): about three times faster than a request each, and they no longer take the browser's connections. With an older Kelbo, or when the WebSocket cannot be opened, they go over HTTP as before.

## [4.2.3] - 2026-12-30

### Fixed
- Language servers: messages to a server go through a queue written by a thread of its own, as Node does. Before, a message was written to the server's stdin directly, and when the server was busy and not reading (Angular on a large file) the write waited, holding the lock every other message needed: the replies to the server's own requests could not be sent, every `lsp/change` and request waited too (10 s and more), and the browser, with its few connections all taken, stopped the whole page.

## [4.2.2] - 2026-12-30

### Fixed

- Inlay hints: the range asked to the language server ended one line past the last one when the end of the file was on screen (LSP counts lines from 0), and the TypeScript server, also inside the Angular one, failed with "Debug Failure. Bad line number" and then answered slowly; it now ends at the end of the last line.

## [4.2.1] - 2026-12-29

### Fixed

- The lines of the streams (SSE) reach Kelbo without waiting for its answer, with Kelbo 3.0.0-beta.3 or later: the handler that writes them is no longer held by every line (with the terminal, the input and the opening of the streams could wait seconds while an agent redraws the screen). With older versions of Kelbo as before.

## [4.2.0] - 2026-12-28

### Added

- A panel on the right of the code for the add-ons that ask for it (`dockPane({ side: 'right' })`), resized by dragging its left edge; the agents of the terminal go there.

### Changed

- The panel under the code shows at most two panes side by side (script output, HTTP response, terminal…): with more open, tabs choose which ones are seen.

## [4.1.0] - 2026-12-27

### Changed

- Back to the web interface of 3.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [4.0.0] - 2026-12-26

### Changed
- **Native interface (Kelbo 3).** The sidebar is native (`ui.json`): quick open, project search, new file and folder, reload; the project select and the branch; the file tree with git colors, the open file, unsaved files and a `…` menu (new, rename, delete) on every row; search and replace with the options, the results by file with the replacement preview, skip and replace in a file or everywhere; the outline with its filter and the symbol under the cursor. The editor itself (tabs, CodeMirror, language servers, previews, dock and add-ons) does not change: it is in a web block that mounts `view.js`, which still keeps the old sidebar's markup (hidden) for its state and sends the native one a snapshot of it. Opened from another section with `{ project, path, line, column }` or `{ file }`, it opens the file at that line. `style.css` is now `view.css`.
- Requires `kelbo3 >=3.0.0-alpha.8`.

## [3.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/`, executable `kelbo-editor`, downloaded by Kelbo 3 from the release of the tag): same routes, answers (JSON key order included), errors and translations as 2.17.0, compared request by request on a project with links, git (subfolder project, renames, deletions), CodeIgniter routes, a fake Prettier and ESLint and two fake language servers. Search and replace use an ECMAScript regular expression engine on UTF-16 text, so patterns, `$1`/`$<name>`/`` $` ``/`$'` references, columns and lengths work as in JavaScript; only the wording of an invalid expression's error differs (it is not V8's). Prettier and ESLint run with `node` from `KELBO_NODE` or the `PATH`. The language servers still come from the JavaScript provider extensions (`lsp-typescript`, `lsp-angular`, …), called through Kelbo 3. Kelbo 2 keeps installing 2.17.0.

## [2.17.0] - 2026-12-24

### Changed
- **No more polling**: files changed on disk and the git state are no longer checked every few seconds (every 3 s and every 15 s) but signalled by the server as they happen, through a file watcher on the folders open in the tree and those of the open tabs, plus the git folder (`GET /projects/:id/watch`, SSE; one non-recursive watch per folder, so `node_modules` and the like cost nothing until opened). Files created, renamed or deleted from outside now also appear in the tree on their own. With the section hidden nothing is read: the check runs when coming back to it, to the window or to the browser tab.

## [2.16.0] - 2026-12-23

### Added
- **Files changed on disk while open** (by an agent in a terminal, another editor, `git checkout`…) are taken into the tabs, checked every 3 seconds while the editor is shown and when the window gets the focus. A tab without changes gets the new text as line-by-line changes, so the cursor, the selection and the scroll stay where they were and Ctrl/⌘+Z undoes them; a tab with unsaved changes keeps them and shows *Changed on disk* in the status bar (a click reloads it).
- Add-on points `dock` (a pane in the panel under the code) and `actions` (status bar buttons and code menu items, with the file, the cursor and the selection), see ADDONS.md. Used by the `terminal` extension for the terminal of the project and the agents.

## [2.15.0] - 2026-12-23

### Added
- **Quick fixes and code actions** (Ctrl/⌘+., the problem tooltip, the context menu): the language servers' fixes and refactorings (add the missing import, extract to a function or a constant, organize imports…) and the ESLint fixes and suggestions of the line, plus *Fix all ESLint problems* of the file. Actions with a command run on the server (only the commands it declares or proposed); see LSP.md.
- **Replace in project**: a replace field under the project search, with the preview of each change, a button to skip single hits and *Replace in this file* / *Replace all* after a confirmation. Regular expressions use `$1`, `$<name>`, `$&`; unsaved open tabs are changed in the tab (and stay to be saved), the other files on disk.
- **Author of the line** (git blame): next to the line of the cursor, author, how long ago and the message of its commit, computed on the text of the editor (changed lines are *not committed yet*); a click shows the commit (message, author, date, files changed, copy the id). It can be hidden from the context menu.
- **Breadcrumb above the code**: folders › file › the symbols around the cursor (class › method); a click on a folder lists its files, on the file its symbols, on a symbol the ones at the same level. It can be hidden from the context menu.
- **Preview next to the code** (*Preview* in the status bar, Ctrl/⌘+Shift+V): Markdown, updated while typing and scrolled with the editor, with tables, task lists, the project's images and links that open the other files (double click on a block goes to its line; HTML in the text is shown as text). Other kinds come from add-ons at the new `preview` point (see ADDONS.md): the **Swagger** extension adds the OpenAPI preview of `.yaml`/`.json` specifications.
- **Colors in the style sheets**: a swatch before each color of CSS, SCSS, Less, `<style>` blocks and `style` attributes (not on `#id` selectors); a click opens the browser's color chooser, the eyedropper and the value to type, and the new color keeps the format it was written in (`#abc`, `#aabbccdd`, `rgb()`/`hsl()` with commas or spaces). *Open in the Color picker* (with the `color-picker` extension) sends it there for shades, contrast and palettes, and its *Use* button puts the chosen color back into the file.
- Add-on point `preview` (`addPreview`).

## [2.14.0] - 2026-12-23

### Added
- **Component files in the status bar**: on the files of an Angular component (`user-card.component.ts`, `.html`, `.css`/`.scss`/`.sass`/`.less`, `.spec.ts`, also with the Angular 20 names `user-card.ts`, `user-card.html`…) a group of buttons *TS · HTML · SCSS · Test* opens the other files; with an inline template or inline styles the button goes to the `template:` / `styles:` line of the `.ts`. **Alt+O** goes to the next one.
- **Language-server providers can say they are not for a project** (`applies({ root, file })`, see LSP.md): no server and no *unavailable* chip there. Used by `lsp-angular`.
- Angular's project loading is shown on its chip.

### Changed
- **More language servers on the same file**: references are merged from all of them, the outline and the signature come from the first that answers, rename uses the one that proposes the most edits. Before, only the first server was asked, so with Angular next to TypeScript the outline of a `.ts` could be empty.

## [2.13.0] - 2026-12-23

### Added
- **Tab menu** (right click on a tab): *Close*, *Close others*, *Close to the left*, *Close to the right*, *Close saved*, *Close all*, *Copy path*, *Reveal in the tree*. Unsaved tabs ask one at a time; *Cancel* stops the ones after.
- **Tabs reordered by drag and drop**, with a mark where they land; the order is kept with the open tabs.

## [2.12.2] - 2026-12-23

### Fixed
- **Go to definition** (F12, menu, paths in the outputs, *Open in the code*) into another tab put the cursor on the right line but could leave the view where the file was before: the scroll position of the tab, restored on the next frame, overwrote the jump. The view now centres the target line, also when the editor was hidden (opened from another section).

## [2.12.1] - 2026-12-23

### Fixed
- A file that could not be sent to the language servers (e.g. *request entity too large* from Kelbo before 2.58.1, for files above 100 KB) left the status bar without any sign: now a *Language server* chip shows the reason and its dialog offers *Try again*.

## [2.12.0] - 2026-12-23

### Added
- **Language server at work**: while a server indexes the project or does other long work (`$/progress`, and Intelephense's own indexing notices), its chip in the status bar spins and shows the percentage (*PHP · indexing 42%*); the tooltip says what it is doing (e.g. *150 of 805 files*) and that errors, definitions and completions may be missing until it is done.
- **Active file in the tree**: switching to a tab opens the folders down to its file in the sidebar, highlights it and scrolls it into view.

## [2.11.0] - 2026-12-23

### Added
- **Edit and send** the last HTTP call (✎ in the status bar and in the response panel): a dialog with method, URL, user type of the section, query parameters, headers and body (none, JSON, text), sent through the HTTP section like the others; the edited request becomes the last call. File and multipart bodies stay as they are.

## [2.10.1] - 2026-12-23

### Fixed
- The headers of the bottom panel (npm output, HTTP response) showed through the dialogs of the editor, e.g. the keyboard shortcuts: they were `<header>` elements, which Kelbo keeps sticky above the rest of the section.

## [2.10.0] - 2026-12-23

### Added
- **HTTP routes in the margin**: a ▶ on the lines that define a route (Express, found by the HTTP section for the sections linked to the project; CodeIgniter 4 `app/Config/Routes.php` with groups, `match` and `resource`; CodeIgniter 3 `config/routes.php` and the public methods of the controllers) and on the controller methods that handle it. The menu sends the request (route parameters without a section variable are asked first), opens it in the HTTP section (an existing request for that route, or a new one), or goes to the controller or to the route definition. Requests go through the project's HTTP section, with its variables, active environment and logins; a project without one is offered a new section.
- **Response under the editor**, in a bottom panel shared with the output of the npm scripts: with both open they sit side by side. Status, time, size, headers and the body (JSON as a tree); *Send again*, *Open in the code* and, for saved requests, *Open the request in the HTTP section*. The panel height is dragged from its top edge and kept in the browser.
- **`.http` / `.rest` files** (REST Client format): colours, a ▶ for every request and Ctrl/⌘+Alt+R for the one under the cursor; `@name = value` file variables, `###` separators, `# @name` label, `# @user` to send it as a user type of the section, headers and body (JSON recognised). The other `{{variables}}` are filled in by the HTTP section.
- **Last HTTP call** sent again from the status bar: the one made from the editor or from the HTTP section (Kelbo 2.58 / HTTP 1.6 or later, add-on point `request-sent`).
- **Open in the code** on the responses of the HTTP section (add-on `response-actions`): the file and line of the route that handles the request, also with the app in a subfolder or behind `index.php`.

### Changed
- The npm script output opens in the editor's own bottom panel instead of the Kelbo output drawer.

## [2.9.0] - 2026-12-23

### Added
- **SQL inside PHP strings**, coloured as SQL and with tables, columns and keywords completed from the database chosen in the status bar: heredoc and nowdoc with the `SQL` label (`<<<SQL`), strings preceded by `/*sql*/`, and strings that start like a query (`SELECT` in capitals, `select … from`, `INSERT INTO`, `UPDATE … SET`, `DELETE FROM`, `REPLACE INTO`, `WITH … AS (`, `CREATE/ALTER/DROP TABLE`…). Interpolated variables (`$id`, `{$row->id}`) stay PHP; text like "Select an option" is left alone.

## [2.8.0] - 2026-12-23

### Added
- **Tables and columns completed in SQL from a database** of the database extension (`db-client`): in `.sql` files and in the queries inside JavaScript/TypeScript templates (`/*sql*/\`…\``, ``sql`…` ``), table and view names are completed with their kind, and after `table.` its columns with their type and comment; inside templates the SQL keywords too. The database is chosen from the chip in the status bar (connections linked to the project first, then the database), remembered per project in the browser; without a choice, the first connection linked to the project with its default database is used. The schema is read once and kept for 10 minutes, and can be read again from the same menu.

## [2.7.0] - 2026-12-23

### Added
- Messages that a language server addresses to the user (`window/showMessage`, `window/showMessageRequest`) are shown as notifications, with the name of the server; before, only errors and warnings ended up in the server's log.

## [2.6.1] - 2026-12-23

### Fixed
- The buttons of the status bar no longer flicker while moving the cursor or typing: the bar is updated in parts, and only the part that changed is redrawn (before, the whole bar was rewritten at every cursor move).

## [2.6.0] - 2026-12-23

### Added
- **Minimap** on the right of the code: the file in small with its colours, the visible part highlighted, the lines changed since the last commit marked at its side (green added, yellow modified, red removed) and errors and warnings coloured; click or drag on it to scroll. It can be hidden from the context menu (remembered in the browser). Built on `@replit/codemirror-minimap` 0.5.2 (MIT), now in the CodeMirror bundle.

### Fixed
- The enclosing blocks kept at the top no longer cover the minimap.

## [2.5.0] - 2026-12-23

### Added
- **Outline of the file** at the bottom of the sidebar: classes, interfaces, functions, methods, properties, constants, nested as in the code, with an icon per kind and a filter; click one to go there, and the symbol the cursor is in is marked while you move. From the language server (`textDocument/documentSymbol`) when there is one, otherwise from the syntax tree (JavaScript, TypeScript, PHP, Python, CSS rules, Markdown headings). It can be collapsed (remembered in the browser).

## [2.4.0] - 2026-12-23

### Added
- **Output of an npm script under the editor** (with the npm extension): the terminal button in the status bar lists the scripts of the project's `package.json` to run and the processes of the project that are running or ended; the output appears in the drawer under the editor, with its colours and the file paths clickable to open them at the line, and with buttons to stop, restart or detach it (the script keeps running and can be attached again).
- **A file opened again goes back where it was closed**: line, cursor and scroll of the closed files are kept per project in the browser (the last 300), also for the next day.

## [2.3.0] - 2026-12-23

### Added
- **Enclosing blocks stay at the top while scrolling** (sticky scroll): the opening lines of the class, function, loops and conditions that contain the first visible line, with their line number and colours; click one to go there. From the syntax tree, so for every language with a parser (JavaScript, TypeScript, PHP, Python, CSS, HTML…), not only with a language server. It can be switched off from the context menu (remembered in the browser).

## [2.2.1] - 2026-12-23

### Fixed
- **Find (Ctrl/⌘+F) kept only the last letter typed**: while typing, the jump to the first result selected the whole text of the field, so the next letter replaced it. Enter and Shift+Enter no longer select it either, so you can go on typing after moving to the next result.

## [2.2.0] - 2026-12-23

### Added
- **Context menu on the code** (right click): go to definition, go to type definition, find references, rename symbol (when a language server handles the file, also while it is still starting), cut, copy, paste, toggle comment, format with Prettier, show or hide the parameter names.
- **Parameter names next to the arguments** (inlay hints of the language server, e.g. `total(shapes: [sq], scale: 2)`), for the visible part of the file and updated while you type; they can be hidden from the context menu (remembered in the browser).
- **SQL inside JavaScript and TypeScript templates is highlighted as SQL**: templates tagged `sql`, `SQL`, `db.sql`, `sql.raw` (also an alias of `String.raw` named `SQL`) or preceded by the `/*sql*/` comment; the `${…}` parts stay code.

### Fixed
- The list of references shows the current text of files with unsaved changes, not the text on disk.

## [2.1.2] - 2026-12-23

### Fixed
- **The open files of each project are remembered** (in the browser, not in the configuration): switching to another project and back, or opening Kelbo again the next day, gives back the same tabs, the active one and the cursor position. Before, switching project wiped the saved tabs of the project being opened, so they were restored only by reloading the page. Files opened by a link before the restore arrives stay open, after the saved ones.

## [2.1.1] - 2026-12-23

### Fixed
- After an update the browser could keep the previous CodeMirror bundle in its cache for a day, and the editor did not start (`CM.hoverTooltip is not a function`): the bundle address now carries the extension version.
- When CodeMirror could not be prepared (as with that old bundle) every file opened showed *Cannot read properties of null (reading 'extension')*; now the editor says it did not load and asks to reload the page.

## [2.1.0] - 2026-12-23

### Added
- **Language servers from other extensions** (capability `language-server`, see [LSP.md](LSP.md)): when an extension provides the server for the file (TypeScript and JavaScript with `lsp-typescript`), completion comes from the server (members, auto-imports), hover shows type and documentation, the signature of the function follows the arguments you write (Ctrl/⌘+Shift+Space), F12 or Ctrl/⌘+click goes to the definition also in another file, Shift+F12 lists the references, F2 renames across the project (the changed files open in tabs, to review and save), and the problems of the server are shown with ESLint's. A chip in the status bar shows the state of each server, with the reason when it is not available; click it to restart it.

### Changed
- Alt+click adds a cursor and Shift+Alt+drag selects a rectangle; Ctrl/⌘+click now goes to the definition.
- In the file tree, ordinary files have the full text colour and the files ignored by git are dimmed, so the two are easy to tell apart.

## [2.0.0] - 2026-12-23

### Changed
- **The editor is now CodeMirror 6** instead of a text area with highlight.js on top. Everything that was there stays (tabs, find and replace, go to line, comments, brackets, line operations, Prettier, changed lines in the margin with *Restore as in the commit*, tabs restored, links from the outputs and the Git section, master password), with CodeMirror's own editing underneath: undo and redo **per tab**, kept while you switch tabs; large files highlighted and fast (no more 300 KB limit, only the visible part is drawn); better indentation for each language.
- Colours of the syntax, selection, gutters, panels and tooltips come from the variables of the active Kelbo theme; CodeMirror's own texts (folding, completion, problems) are in the Kelbo language.
- Languages through CodeMirror modes: JavaScript/TypeScript (also JSX/TSX), HTML (also Vue and Svelte files), CSS, SCSS, Sass, Less, PHP, JSON, YAML, Markdown, SQL, XML, Python, Java, C/C++, C#, Go, Rust, Kotlin, Swift, shell, PowerShell, Ruby, Lua, Perl, R, INI, TOML, Dockerfile, Nginx, CMake, diff. The status bar shows the language name.

### Added
- **Multiple cursors**: Ctrl/⌘+D adds the next occurrence of the selection, Alt+click (⌘+click on macOS) adds a cursor, Alt+drag selects a rectangle; typing, deleting and the line operations work on every cursor. The status bar shows how many cursors there are.
- **Folding**: arrows in the margin, Ctrl+Shift+[ / ] (⌥⌘[ / ⌥⌘] on macOS).
- **Completion** while typing: the language keywords and the words of the file (Ctrl+Space to ask for it, Enter or Tab to accept).
- **Problems from the project's ESLint**: when the project has `eslint` in `node_modules` (from the file's folder up), JavaScript, TypeScript, Vue and Svelte files are checked while you type, with the project's configuration and on the text in the editor (also before saving): wavy underline, marker in the margin, message on hover, the count in the status bar and the list (Ctrl/⌘+Shift+M, F8 for the next one). When ESLint cannot check the file (no configuration, configuration error) the status bar says so, with the message.
- Occurrences of the selected word are highlighted in the file.

### Removed
- highlight.js (`vendor/highlight.min.js`): the colours come from CodeMirror. CodeMirror and its language modes are one file, `vendor/codemirror.min.js`, made by `npm run vendor:codemirror` in this repository (sources in `scripts/codemirror`, exact versions, MIT).

## [1.5.0] - 2026-12-22

### Added
- **Line operations**: Alt+↑/↓ moves the lines up or down, Shift+Alt+↑/↓ copies them above or below, Ctrl/⌘+Shift+K deletes them, Ctrl/⌘+D selects the word under the cursor and then its next occurrence; all of them undoable.
- **Matching bracket**: the bracket next to the cursor and its partner are boxed; Ctrl/⌘+Shift+\ jumps to the partner.
- **Changed lines in the margin**: green bars for lines added since the last commit, blue for changed lines, a red mark where lines were removed, updated while you type (also before saving); a click shows the block as it was in the commit and as it is now, with *Restore as in the commit* (undoable). New files not yet committed are marked as added.
- **Tabs restored**: the open files of each project, the active one and the cursor and scroll positions come back after a page reload; files deleted in the meantime are left out. Only paths and positions are kept in the browser, the text is read again from disk (behind the master password, when it is set).

## [1.4.0] - 2026-12-22

### Added
- **Find and replace in the file**: Ctrl/⌘+F, and Ctrl+H or ⌥⌘F with the replace row; match case, whole word and regular expression (with `$1` in the replacement); results highlighted in the text and counted, Enter / Shift+Enter or F3 / Shift+F3 to move between them, *Replace* and *Replace all* (one undo step).
- **Quick open** (Ctrl/⌘+P or the button in the sidebar): a file of the project by name, with fuzzy matching that prefers the file name; the files are those tracked by git plus the new ones not ignored, or, without git, the folder without dependencies and builds (`node_modules`, `dist`, `vendor`…).
- **Search in the project** (Ctrl/⌘+Shift+F or the button in the sidebar): text or regular expression, match case and whole word, in the same files; results grouped by file, a click opens the file at the match. The search runs in a worker and stops after 15 seconds, so a slow regular expression cannot block Kelbo.
- **Go to line** (Ctrl+G, `line` or `line:column`), **comment and uncomment** the lines (Ctrl/⌘+/, with the comment of the language), brackets and quotes **closed automatically** (skipped when typed again, around the selection, removed together by Backspace), Enter between two brackets indents the line in between.
- **Format** with the project's own Prettier (`node_modules/prettier`, from the file's folder up, with the project's configuration): *Format* in the status bar or Shift+Alt+F; the text changes in the editor, undoable, and is saved when you save.
- **Links with the other sections**: file paths in the output drawers (an Angular or TypeScript error like `src/app/app.component.ts:12:5`, a Node stack trace, `C:\x\a.cs(10,4)`) open the file at the line, with the paths of an NPM script resolved in its project (Kelbo 2.57 or later); *Open in the editor* in the Git section. Other extensions open a file with `ctx.open('editor', { project, path, line, column })` or `{ file }` with an absolute path.
- The ⌨ button in the status bar lists the keyboard shortcuts.

## [1.3.0] - 2026-12-22

### Changed
- Confirmations are **Kelbo dialogs** instead of the browser's: closing a tab with unsaved changes offers *Save and close* (Enter), *Close without saving* and *Cancel*; switching project with unsaved files offers to save them all first; a file changed on disk can be overwritten or taken from disk; reload from disk and delete ask in a dialog too. Only closing or reloading the page keeps the browser's warning, which no page can replace.

### Fixed
- "1 lines" in the status bar: line counts and the unsaved files count use plural forms.

## [1.2.0] - 2026-12-22

### Added
- **New files and folders, rename, delete**: buttons in the sidebar head (in the folder chosen last in the tree) and the right-click menu of files and folders. A name with `/` creates the missing folders too (`lib/util.ts`); rename also moves inside the project, never over an existing entry; deleting a folder deletes everything in it, after a confirmation that warns about unsaved changes. Open tabs follow a rename and close on delete. A link is renamed or deleted itself, never what it points to; `.git` is never touched.

### Changed
- The **Diff** button uses the Git section: it is shown only when the *Git* extension is installed and the file has changes, and opens its diff of the saved file (unified or side by side, with the whole file, the revert of blocks…). With Kelbo older than 2.56 it opens the Git section on the repository only. The diff of the editor itself, added in 1.1.0, is removed.

## [1.1.0] - 2026-12-22

### Added
- **Git**: in the sidebar the branch of the project, and files and folders coloured by their state, with the same colours as the Git section (modified, added, untracked, deleted, renamed, in conflict; ignored ones dimmed). A folder takes the colour of the most important change inside it; the project can be a subfolder of the repository. The state is read again on save, on ↻, when returning to the section and every 15 seconds while it is shown; the state of the open file is in the status bar.
- **Diff** button in the status bar: the differences between the last commit and the text in the editor, unsaved changes included, with the old and new line numbers and 3 unchanged lines around each change; a file not in the last commit is shown as all new.

### Changed
- The editor is behind the **master password**: folders, files and git need the vault unlocked, and Kelbo asks for the password when the section is opened. When the vault locks (by hand or after the inactivity timeout) the tree, the tabs and the text are hidden until it is unlocked again; unsaved changes stay.

## [1.0.0] - 2026-12-22

### Added
- **Editor** section: in the sidebar a project is chosen and its folders and files are shown, one folder loaded at a time (folders first, `.git` hidden, at most 2,000 entries per folder); ↻ reloads the open folders.
- Files open in **tabs** (a dot on modified ones, middle click closes); binary files and files above 2 MB are not opened.
- **Syntax highlighting** with [highlight.js](https://highlightjs.org) 11 (BSD-3-Clause, in `vendor/`), coloured with the tokens of the active theme: JavaScript, TypeScript, PHP, HTML/XML (Angular and Vue templates too), CSS, SCSS, Less, JSON, YAML, Markdown, SQL, shell, INI/`.env`, Python and more, chosen from the file name; files above 300 KB are shown without colours.
- **Line numbers**, line and column of the cursor, Tab and Shift+Tab to indent and unindent (with the file's own indentation: tabs or the spaces it uses), Enter keeps the indentation of the line; undo and redo of the browser.
- **Saving** with Ctrl/⌘+S or *Save*, in place (permissions, owner and links of the file stay): if the file changed on disk after it was opened, Kelbo asks before overwriting it; *Reload from disk*. Read-only files are shown as such. The page warns before closing with unsaved changes.
- Every path stays inside the project folder, links included; only existing files are written.
