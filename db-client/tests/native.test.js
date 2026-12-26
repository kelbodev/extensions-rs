// Sezione ibrida: sidebar nativa (ui.json: cartelle, connessioni, albero con database, tabelle,
// campi, indici e foreign key), blocco web workspace.js (editor, risultati, griglia…), widget
// nativo; con un MySQL usa e getta, se mysqld è installato
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { startServer } = require('../../installable/testkit');
const { startMysql } = require('./mysql');

let srv, db;
const api = (m, p, body) => srv.request(m, `/api/ext/db-client${p}`, body !== undefined ? { body } : {});
const op = (name, body) => api('POST', `/native/${name}`, body);
const tree = q => api('GET', `/native/tree?${new URLSearchParams(q || {})}`).then(r => r.json);

before(async () => {
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: '/tmp' }] }, {});
  db = await startMysql();
});
after(() => { srv?.stop(); db?.stop(); });

test('manifest: sidebar nativa e blocco web del workspace', async () => {
  const e = (await srv.request('GET', '/api/core/extensions')).json.find(x => x.code === 'db-client');
  assert.equal(e.state, 'ok', JSON.stringify(e.error));
  assert.deepEqual(e.frontend.web, ['workspace.js', 'workspace.html', 'workspace.css']);
  assert.equal((await srv.request('GET', '/ext/db-client/workspace.js')).status, 200);
  assert.equal((await srv.request('GET', '/ext/db-client/setting.json')).status, 404);
  // vault non ancora creato: la sidebar chiede la master password
  assert.deepEqual(await tree(), { locked: true, uninitialized: true, rows: [], none: false });
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-db' } });
  assert.deepEqual(await tree(), { locked: false, rows: [], none: true });
  assert.equal((await op('nope', {})).status, 400);
  assert.equal((await op('toggle', { key: 'x|../../etc' })).status, 400);
});

test('cartelle e connessioni nell\'albero, widget del progetto', async () => {
  const f = await api('POST', '/folders', { label: 'Locali' });
  assert.equal(f.status, 200, f.text);
  const c = await api('POST', '/connections', { id: 'remota', label: 'Remota', host: 'db.example.invalid', port: 3306, user: 'u', password: 'p', folder: f.json.id, projectId: 'app', readOnly: true });
  assert.ok(c.status < 300, c.text);
  let t = await tree({ conn: 'remota' });
  assert.deepEqual(t.rows.map(r => [r.kind, r.depth, r.label]), [['folder', 0, 'Locali'], ['conn', 1, 'Remota']]);
  assert.deepEqual([t.rows[1].active, t.rows[1].icon, t.rows[1].sub], [true, 'lock', 'u@db.example.invalid:3306']);
  // cartella chiusa e riaperta
  await op('toggle', { key: t.rows[0].key });
  t = await tree();
  assert.deepEqual(t.rows.map(r => [r.kind, r.open]), [['folder', false]]);
  await op('toggle', { key: t.rows[0].key });
  // widget: senza tunnel la prova parte da sola (qui fallisce: dominio .invalid)
  const w = (await api('GET', '/native/widget?project=app')).json;
  assert.deepEqual(w.rows.map(r => [r.id, r.failed, r.notTested]), [['remota', true, false]]);
  assert.equal(w.failed, 1);
  assert.ok(w.rows[0].err.code.startsWith('db-client.'), JSON.stringify(w.rows[0].err));
  assert.equal((await api('GET', '/native/widget?project=altro')).json.none, true);
  await api('DELETE', '/connections/remota');
});

test('albero di database, tabelle, campi, indici e foreign key', async t => {
  if (!db) return t.skip('mysqld non installato');
  const c = await api('POST', '/connections', { id: 'shop', label: 'Shop', host: '127.0.0.1', port: db.port, user: 'devdock', password: 'devdock-pass', database: 'app' });
  assert.ok(c.status < 300, c.text);
  const s = (await op('select', { conn: 'shop' })).json.ui;
  assert.deepEqual(s.set, { conn: 'shop', db: '' });
  let rows = (await tree({ conn: 'shop' })).rows;
  const app = rows.find(r => r.kind === 'db' && r.db === 'app');
  assert.ok(app, JSON.stringify(rows));
  assert.equal((await op('useDb', { conn: 'shop', db: 'app' })).json.ui.set.db, 'app');
  rows = (await tree({ conn: 'shop', db: 'app' })).rows;
  assert.equal(rows.find(r => r.kind === 'db' && r.db === 'app').active, true);
  const clienti = rows.find(r => r.kind === 'table' && r.table === 'clienti');
  assert.equal(clienti.depth, app.depth + 1);
  // il filtro tiene solo le tabelle che corrispondono
  const filtered = (await tree({ conn: 'shop', filter: 'LIEN' })).rows.filter(r => r.kind === 'table').map(r => r.table);
  assert.ok(filtered.length && filtered.every(n => n.toLowerCase().includes('lien')), JSON.stringify(filtered));
  // tabella aperta: campi aperti, indici e foreign key chiusi finché non li si apre
  await op('toggle', { key: clienti.key });
  rows = (await tree({ conn: 'shop' })).rows;
  const groups = rows.filter(r => r.kind === 'group');
  assert.deepEqual(groups.map(g => [g.group, g.open]), [['tree.fields', true], ['tree.indexes', false], ['tree.fks', false]]);
  const id = rows.find(r => r.kind === 'col' && r.column === 'id');
  assert.deepEqual([id.icon, id.table, id.db], ['key-round', 'clienti', 'app']);
  await op('toggle', { key: groups[1].gkey });
  await op('toggle', { key: groups[0].gkey });
  rows = (await tree({ conn: 'shop' })).rows;
  assert.ok(!rows.some(r => r.kind === 'col'));
  assert.ok(rows.some(r => r.kind === 'index' && r.label === 'PRIMARY'));
  // riscelta della connessione attiva: chiusa
  await op('select', { conn: 'shop', active: true });
  assert.ok(!(await tree({ conn: 'shop' })).rows.some(r => r.kind === 'db'));
  // widget con la prova della connessione
  await api('PUT', '/connections/shop', { ...c.json, projectId: 'app', password: 'devdock-pass' });
  const w = (await api('GET', '/native/widget?project=app')).json;
  const shop = w.rows.find(r => r.id === 'shop');
  assert.equal(shop?.ok, true, JSON.stringify(w));
  assert.equal((await op('test', { conn: 'shop' })).status, 200);
});
