# Add-ons of the Editor

The Editor accepts add-ons (Kelbo's `addonPoints`, see `docs/EXTENSIONS.md` in the Kelbo repository) from version 2.15.

| Point | What it adds |
|---|---|
| `preview` | A preview next to the code for some files (*Preview* in the status bar, Ctrl/⌘+Shift+V) — 2.15 |
| `dock` | A pane in the panel under the code, next to the script output and the HTTP response — 2.16 |
| `actions` | Buttons in the status bar and items in the code menu, given the file, the cursor and the selection — 2.16 |

## `preview`

```json
"addon": { "host": "editor", "version": ">=2.15", "js": "addon.js", "css": "addon.css", "points": ["preview"], "optional": true }
```

```js
// addon.js
export default {
  activate(ctx, editor) {
    editor.addPreview({
      id: 'openapi',                          // one previewer per id; the same id again replaces it
      label: () => ctx.t('preview.label'),    // title of the pane (text, or a function for the active language)
      icon: 'file-code',                      // Lucide name
      matches: ({ path, lang, text }) => /\.ya?ml$/.test(path) && /^openapi:/m.test(text),
      mount(el, { path, text, project, open }) {
        // el: the pane under its title, empty and scrollable; text: the text of the tab (unsaved too)
        // open(file, { line, column }?) opens a file of the same project in the editor
        render(el, text);
        return {
          update(text) { render(el, text); }, // while typing, a moment after the last change
          destroy() { el.innerHTML = ''; },   // the pane is closed, or the tab changes
        };
      },
    });
  },
};
```

- `matches` is called for the active tab when the status bar is drawn: keep it fast (look at the path and the first lines). The first previewer that matches is used; the Editor's own Markdown preview comes after the add-ons.
- The preview is per tab: it stays open when coming back to the tab and is mounted again (a new `mount`) each time the tab is shown.
- `mount` runs inside the Editor's page: escape what comes from the file before putting it in HTML (`ctx.ui.esc`), and remember that the CSP allows images only from Kelbo itself and `data:` URLs.
- An add-on that throws in `mount` gets its error shown in the pane; the editor keeps working.

Used by: `swagger` (OpenAPI 3 and Swagger 2 specifications in Swagger UI).

## `actions` and `dock`

```json
"addon": { "host": "editor", "version": ">=2.16", "js": "addon.js", "points": ["dock", "actions"], "optional": true }
```

```js
export default {
  activate(ctx, editor) {
    const pane = editor.dockPane({ id: 'notes', title: 'Notes', icon: 'notebook-pen' });
    pane.onResize(() => { /* the pane changed size */ });
    pane.onClose(() => editor.refresh());

    editor.addStatusAction({
      id: 'notes', icon: 'notebook-pen',
      label: 'Notes',                              // optional; text or target → text
      title: target => `Notes of ${target.path}`,  // tooltip (the label when missing)
      when: target => !!target?.project,           // shown only when true
      active: () => pane.open,                     // drawn as pressed
      run(target, anchor) {                        // anchor: { x, y, bottom } of the button, for a menu
        pane.title(target.path);
        pane.actions([{ icon: 'trash-2', title: 'Clear', action: () => { pane.body.textContent = ''; } }]);
        pane.body.textContent = '…';
        pane.show();
        editor.refresh();
      },
    });
    editor.addCodeAction({
      id: 'note-here', icon: 'pin',
      label: target => (target.selection ? 'Note on the lines' : 'Note on the line'),
      when: target => !!target?.path,
      run: target => { /* … */ },
    });
  },
};
```

- **target** (also `editor.target()`): `{ project, path, dirty, lang, line, column, selection }` of the active tab — `path` relative to the project folder (`null` with no file open), `line` and `column` from 1, `selection` `{ start, end, text }` (lines from 1; a selection ending at the start of a line does not include that line) only when something is selected. `null` with no project.
- `addStatusAction` / `addCodeAction`: the same `id` again replaces the action. Status bar buttons come before the Editor's own (*Preview*, *Diff*…); code menu items after *Quick fix*. Call `editor.refresh()` when something that `when`, `active` or `label` read has changed.
- `dockPane({ id, title, icon, side })` returns the same pane for the same id: `body` (empty, `position: relative`, no scroll of its own), `title(text)`, `actions(list)` (`[{ icon, label, title, cls, disabled, action(anchor) }]`), `show()`, `close()`, `open`, `visible`, `onClose(fn)`, `onResize(fn)`. The ✕ in its header is the Editor's. Without `side` the pane is in the panel under the code, which shows at most two panes side by side: with more open, tabs choose which ones are seen (`open` stays true for a pane behind a tab, `visible` is false), and the user resizes the panel by dragging its top edge. With `side: 'right'` the pane is in the panel on the right of the code, panes one above the other, resized by dragging its left edge.
- What the add-on puts in the page is its own responsibility: escape text from files and commands (`ctx.ui.esc`).

Used by: `terminal` (the shell of the project and the user's agents under the code).

