// API: tutto dietro la master password, contenuto mai in chiaro in config.json, liste e voci,
// note con il controllo delle modifiche concorrenti, cambio e reset della master password
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const kit = require('../../testkit');
// in Rust (2.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('notes', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
let srv;
before(async () => {
  srv = await startServer({ projects: [{ id: 'shop', label: 'Shop', path: tmpDir() }] }, { install: [EXT] });
});
after(() => srv?.stop());

const api = (method, p, body) => srv.request(method, `${p.startsWith('/vault') ? '/api/core' : '/api/ext/notes'}${p}`, { body });
const G = '/boards/%40general';

test('senza vault sbloccato non si legge né si scrive', async () => {
  let r = await api('GET', '/boards');
  assert.deepEqual([r.status, r.json.code], [423, 'core.vault_missing']);
  r = await api('POST', `${G}/lists`, { title: 'Spesa' });
  assert.equal(r.status, 423);
  assert.equal((await api('POST', '/vault/init', { password: 'master-password-notes' })).status, 200);
  assert.deepEqual((await api('GET', '/boards')).json.boards, []);
});

test('sezione nativa: bacheche, liste con voci, note, widget del progetto', async () => {
  const boards = (await api('GET', '/native/boards')).json;
  assert.equal(boards.locked, false);
  assert.deepEqual(boards.boards.map(b => b.id), ['@general', 'shop']);
  const op = (name, body) => api('POST', `/native/${name}`, { board: 'shop', ...body });
  assert.equal((await op('addList', { title: 'Rilascio' })).json.ui.close, true);
  let view = (await api('GET', '/native/board?board=shop')).json;
  const list = view.lists[0].id;
  assert.deepEqual((await op('addItem', { list, text: 'uno' })).json.ui.set, { iText: '' });
  await op('addItem', { list, text: 'due' });
  view = (await api('GET', '/native/board?board=shop')).json;
  const [one, two] = view.lists[0].open;
  assert.deepEqual([one.text, one.first, two.last], ['uno', true, true]);
  await op('move', { list, item: two.id, up: true });
  await op('toggleItem', { list, item: one.id, done: true });
  view = (await api('GET', '/native/board?board=shop')).json;
  assert.deepEqual(view.lists[0].open.map(i => i.text), ['due']);
  assert.equal(view.lists[0].doneCount, 1);
  assert.equal(view.lists[0].pct, 0.5);
  assert.equal(view.open, 1);
  await op('addNote', { title: 'Idea', text: 'riga uno\nriga due', color: 'blue' });
  view = (await api('GET', '/native/board?board=shop')).json;
  assert.deepEqual([view.notes[0].shown, view.notes[0].hex], ['Idea', '#58a6ff']);
  // dal widget, senza lista scelta: nella prima lista
  assert.deepEqual((await op('addItem', { list: '', text: 'tre', clear: 'wText' })).json.ui.set, { wText: '' });
  const w = (await api('GET', '/native/widget?project=shop')).json;
  assert.deepEqual(w.lists[0].open.map(i => i.text), ['due', 'tre']);
  assert.equal(w.notes[0].title, 'Idea');
  await op('deleteList', { list });
  await op('deleteNote', { note: view.notes[0].id });
  assert.equal((await api('GET', '/native/board?board=shop')).json.empty, true);
});

test('liste e voci: aggiunta, spunta, testo, ordine, completate tolte; contenuto cifrato', async () => {
  let r = await api('POST', '/boards/shop/lists', { title: 'Rilascio 2.0' });
  assert.equal(r.status, 200);
  const list = r.json.lists[0].id;
  for (const text of ['scrivere il changelog segreto', 'taggare', 'pubblicare']) r = await api('POST', `/boards/shop/lists/${list}/items`, { text });
  const [a, b, c] = r.json.lists[0].items.map(i => i.id);
  assert.deepEqual(r.json.counts, { open: 3, items: 3, lists: 1, notes: 0 });
  assert.doesNotMatch(JSON.stringify(srv.readConfig()), /changelog segreto|Rilascio/);
  assert.ok(srv.readConfig().notesBoards[0].box.data);

  r = await api('PUT', `/boards/shop/lists/${list}/items/${b}`, { done: true });
  const done = r.json.lists[0].items.find(i => i.id === b);
  assert.equal(done.done, true);
  assert.ok(done.doneAt);
  assert.equal(r.json.counts.open, 2);
  r = await api('PUT', `/boards/shop/lists/${list}/items/${a}`, { text: '  scrivere il changelog  ' });
  assert.equal(r.json.lists[0].items[0].text, 'scrivere il changelog');
  r = await api('PUT', `/boards/shop/lists/${list}/items/order`, { ids: [c, a, b] });
  assert.deepEqual(r.json.lists[0].items.map(i => i.id), [c, a, b]);
  assert.equal((await api('PUT', `/boards/shop/lists/${list}/items/order`, { ids: [c, a] })).json.code, 'notes.order_invalid');
  r = await api('POST', `/boards/shop/lists/${list}/clear-done`, {});
  assert.deepEqual(r.json.lists[0].items.map(i => i.id), [c, a]);

  // errori chiari
  assert.equal((await api('POST', `/boards/shop/lists/${list}/items`, { text: '  ' })).json.code, 'notes.item_required');
  assert.equal((await api('POST', `/boards/shop/lists/${list}/items`, { text: 'x'.repeat(1001) })).json.code, 'notes.item_too_long');
  assert.equal((await api('PUT', `/boards/shop/lists/nope`, { title: 'X' })).status, 404);
  assert.equal((await api('POST', '/boards/sconosciuto/lists', { title: 'X' })).json.code, 'notes.project_not_found');
  assert.equal((await api('GET', '/boards/..%2Fx')).status, 400);

  r = await api('GET', '/boards');
  assert.deepEqual(r.json.boards, [{ board: 'shop', counts: { open: 2, items: 2, lists: 1, notes: 0 } }]);
  // pannello 📁 Progetti del core: la bacheca è segnalata prima di rimuovere il progetto
  r = await srv.request('GET', '/api/core/projects/shop/links');
  assert.deepEqual(r.json.links, [{ code: 'notes', key: 'links.board', params: {} }]);
});

test('note: colore, salvataggio, modifica concorrente rifiutata; bacheca vuota tolta', async () => {
  let r = await api('POST', `${G}/notes`, { text: '', x: 40, y: 60 });
  const note = r.json.notes[0];
  assert.equal(note.color, 'yellow');
  r = await api('PUT', `${G}/notes/${note.id}`, { text: 'password del wifi: no, quella va altrove', color: 'blue', updatedAt: note.updatedAt });
  assert.equal(r.status, 200);
  const saved = r.json.notes[0];
  assert.equal(saved.color, 'blue');
  // un'altra scheda con la versione vecchia non sovrascrive
  r = await api('PUT', `${G}/notes/${note.id}`, { text: 'vecchia', updatedAt: note.updatedAt });
  assert.deepEqual([r.status, r.json.code], [409, 'notes.note_changed']);
  assert.equal((await api('PUT', `${G}/notes/${note.id}`, { color: 'rosso' })).json.code, 'notes.color_invalid');
  // titolo facoltativo, ripulito dagli spazi
  assert.equal(note.title, '');
  r = await api('PUT', `${G}/notes/${note.id}`, { title: '  Wi-fi  ' });
  assert.equal(r.json.notes[0].title, 'Wi-fi');
  assert.equal((await api('PUT', `${G}/notes/${note.id}`, { title: 'x'.repeat(201) })).json.code, 'notes.title_too_long');
  assert.equal((await api('PUT', `${G}/notes/${note.id}`, { title: 5 })).json.code, 'notes.title_invalid');
  // posizione libera e dimensioni sulla bacheca; la scheda spostata va sopra le altre
  assert.deepEqual([note.x, note.y, note.w, note.h], [40, 60, 240, 180]);
  r = await api('POST', `${G}/lists`, { title: 'Sopra', x: 100, y: 100 });
  const listId = r.json.lists[0].id;
  assert.ok(r.json.lists[0].z > r.json.notes[0].z);
  r = await api('PUT', `${G}/cards/note/${note.id}`, { x: 500, y: 320, w: 400, h: 300 });
  assert.deepEqual([r.json.notes[0].x, r.json.notes[0].y, r.json.notes[0].w, r.json.notes[0].h], [500, 320, 400, 300]);
  assert.ok(r.json.notes[0].z > r.json.lists[0].z);
  r = await api('PUT', `${G}/cards/list/${listId}`, { w: 360 });
  assert.equal(r.json.lists[0].w, 360);
  for (const [kind, body] of [['note', { w: 100 }], ['note', { h: 5000 }], ['note', { x: -1 }], ['note', { y: 1.5 }], ['list', { h: 300 }]]) {
    assert.equal((await api('PUT', `${G}/cards/${kind}/${kind === 'note' ? note.id : listId}`, body)).json.code, 'notes.size_invalid');
  }
  assert.equal((await api('PUT', `${G}/cards/box/${note.id}`, { x: 1 })).json.code, 'notes.card_not_found');
  await api('DELETE', `${G}/lists/${listId}`);
  assert.doesNotMatch(JSON.stringify(srv.readConfig()), /wifi/);

  r = await api('DELETE', `${G}/notes/${note.id}`);
  assert.deepEqual(r.json.notes, []);
  assert.ok(!srv.readConfig().notesBoards.some(b => b.board === '@general'));
});

test('cambio della master password: contenuto ri-cifrato e ancora leggibile; reset: perso', async () => {
  const before = srv.readConfig().notesBoards[0].box.data;
  let r = await api('POST', '/vault/change', { oldPassword: 'master-password-notes', newPassword: 'nuova-master-password' });
  assert.equal(r.status, 200);
  assert.notEqual(srv.readConfig().notesBoards[0].box.data, before);
  r = await api('GET', '/boards/shop');
  assert.equal(r.json.lists[0].title, 'Rilascio 2.0');

  await api('POST', '/vault/lock', {});
  assert.equal((await api('GET', '/boards/shop')).status, 423);
  assert.equal((await api('POST', '/vault/reset', { confirm: 'RESET' })).status, 200);
  assert.deepEqual(srv.readConfig().notesBoards, []);
});
// le bacheche della 1.x (senza posizioni) sono nei test Rust di src/main.rs
