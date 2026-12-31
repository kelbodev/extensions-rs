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

const fs = require('fs');
const PNG = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), Buffer.from('contenuto-segreto-png')]);
const imagesDir = () => path.join(srv.home, 'data', 'notes', 'images');
let imageNote;

test('immagini delle note: cifrate su disco, chiave mai alla pagina, tipi e dimensioni controllati', async () => {
  let r = await api('POST', '/boards/shop/notes', { text: 'con immagine' });
  imageNote = r.json.notes.at(-1).id;
  const base = `/boards/shop/notes/${imageNote}/images`;
  assert.equal((await api('POST', base, { data: Buffer.from('<svg onload="alert(1)"/>').toString('base64') })).json.code, 'notes.image_type');
  assert.equal((await api('POST', base, { data: 'non base64!' })).json.code, 'notes.image_invalid');
  assert.equal((await api('POST', base, {})).json.code, 'notes.image_required');
  assert.equal((await api('POST', base, { data: 'A'.repeat(12 * 1024 * 1024) })).json.code, 'notes.image_too_large');
  assert.equal((await api('POST', '/boards/shop/notes/nope/images', { data: PNG.toString('base64') })).status, 404);
  r = await api('POST', base, { data: PNG.toString('base64') });
  assert.equal(r.status, 200);
  const img = r.json.notes.find(n => n.id === imageNote).images[0];
  assert.deepEqual(Object.keys(img), ['id', 'type']);
  assert.equal(img.type, 'image/png');
  // file cifrato: niente contenuto in chiaro, e nemmeno nel config
  const file = fs.readFileSync(path.join(imagesDir(), `${img.id}.img`));
  assert.equal(file.includes(Buffer.from('contenuto-segreto-png')), false);
  assert.doesNotMatch(JSON.stringify(srv.readConfig()), /contenuto-segreto/);
  r = await api('GET', `${base}/${img.id}`);
  assert.deepEqual([r.json.type, Buffer.from(r.json.data, 'base64').equals(PNG)], ['image/png', true]);
  assert.equal((await api('GET', `${base}/${'0'.repeat(32)}`)).json.code, 'notes.image_not_found');
  assert.equal((await api('GET', `${base}/..%2F..%2Fconfig`)).status, 404);
  // testo salvato dopo: l'immagine resta
  const n = (await api('GET', '/boards/shop')).json.notes.find(x => x.id === imageNote);
  r = await api('PUT', `/boards/shop/notes/${imageNote}`, { text: 'testo nuovo', updatedAt: n.updatedAt });
  assert.equal(r.json.notes.find(x => x.id === imageNote).images.length, 1);
  // tolta: anche il file
  const second = (await api('POST', base, { data: PNG.toString('base64') })).json.notes.find(x => x.id === imageNote).images[1];
  r = await api('DELETE', `${base}/${second.id}`);
  assert.equal(r.json.notes.find(x => x.id === imageNote).images.length, 1);
  assert.equal(fs.existsSync(path.join(imagesDir(), `${second.id}.img`)), false);
  // nota tolta: i suoi file anche
  const other = (await api('POST', '/boards/shop/notes', { text: 'temporanea' })).json.notes.at(-1).id;
  const tmpImg = (await api('POST', `/boards/shop/notes/${other}/images`, { data: PNG.toString('base64') })).json.notes.find(x => x.id === other).images[0];
  await api('DELETE', `/boards/shop/notes/${other}`);
  assert.equal(fs.existsSync(path.join(imagesDir(), `${tmpImg.id}.img`)), false);
  assert.deepEqual(fs.readdirSync(imagesDir()), [`${img.id}.img`]);
});

test('cambio della master password: contenuto ri-cifrato e ancora leggibile; reset: perso', async () => {
  const before = srv.readConfig().notesBoards[0].box.data;
  let r = await api('POST', '/vault/change', { oldPassword: 'master-password-notes', newPassword: 'nuova-master-password' });
  assert.equal(r.status, 200);
  assert.notEqual(srv.readConfig().notesBoards[0].box.data, before);
  r = await api('GET', '/boards/shop');
  assert.equal(r.json.lists[0].title, 'Rilascio 2.0');
  // le immagini restano leggibili: la loro chiave è nella bacheca ri-cifrata
  const img = r.json.notes.find(n => n.id === imageNote).images[0];
  assert.equal((await api('GET', `/boards/shop/notes/${imageNote}/images/${img.id}`)).status, 200);

  await api('POST', '/vault/lock', {});
  assert.equal((await api('GET', '/boards/shop')).status, 423);
  assert.equal((await api('POST', '/vault/reset', { confirm: 'RESET' })).status, 200);
  assert.deepEqual(srv.readConfig().notesBoards, []);
  assert.equal(fs.existsSync(imagesDir()), false);
});
// le bacheche della 1.x (senza posizioni) sono nei test Rust di src/main.rs
