// Interfaccia nativa (ui.json, widget.json): connessioni nella sidebar per cartella, albero di
// database e tabelle, dati a pagine e struttura di una tabella, query con la conferma delle
// modifiche, connessione nuova dal dialogo; con un MySQL usa e getta, se mysqld è installato
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { startServer } = require('../../installable/testkit');
const { startMysql } = require('./mysql');

let srv, db;
const api = (m, p, body) => srv.request(m, `/api/ext/db-client${p}`, body !== undefined ? { body } : {});
const op = (name, body) => api('POST', `/native/${name}`, body);
const get = (p, q) => api('GET', `/native/${p}?${new URLSearchParams(q)}`);

before(async () => {
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: '/tmp' }] }, {});
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-db' } });
  db = await startMysql();
});
after(() => { srv?.stop(); db?.stop(); });

test('manifest: sezione e widget nativi, niente pagina web', async () => {
  const e = (await srv.request('GET', '/api/core/extensions')).json.find(x => x.code === 'db-client');
  assert.equal(e.state, 'ok', JSON.stringify(e.error));
  assert.equal((await get('conns', {})).json.none, true);
  assert.equal((await get('view', { conn: 'nessuna' })).json.none, true);
  assert.deepEqual((await get('result', { conn: 'x' })).json, { none: true });
  assert.equal((await op('nope', {})).status, 400);
});

test('cartella e connessione dal dialogo, sidebar e widget del progetto', async () => {
  const f = await op('saveFolder', { id: '', label: 'Locali' });
  assert.equal(f.status, 200, f.text);
  const folder = (await get('conns', {})).json.folders[0];
  assert.equal(folder.label, 'Locali');
  const opts = (await get('options', { engine: 'mysql' })).json;
  assert.ok(opts.engines.some(e => e.value === 'mysql'));
  assert.equal(opts.fields.host, true);
  const n = (await op('newConn', { folder: folder.id })).json.ui;
  assert.deepEqual([n.open, n.set.cFolder], ['conn', folder.id]);
  const saved = await op('saveConn', { id: '', label: 'Prova remota', engine: 'mysql', host: 'db.example.invalid', port: '3306', user: 'u', password: 'p', database: '', folder: folder.id, project: 'app', readOnly: true });
  assert.equal(saved.status, 200, saved.text);
  assert.equal(saved.json.ui.set.conn, 'prova-remota');
  const conns = (await get('conns', { conn: 'prova-remota' })).json;
  assert.deepEqual(conns.folders[0].conns.map(c => [c.id, c.sub, c.active, c.readOnly]), [['prova-remota', 'db.example.invalid:3306', true, true]]);
  const w = (await get('widget', { project: 'app' })).json;
  assert.deepEqual(w.rows.map(r => r.id), ['prova-remota']);
  const edit = (await op('editConn', { conn: 'prova-remota' })).json.ui.set;
  assert.deepEqual([edit.cHost, edit.cPort, edit.cHasPassword, edit.cPassword, edit.cProject], ['db.example.invalid', '3306', true, '', 'app']);
  const del = await op('deleteConn', { conn: 'prova-remota' });
  assert.equal(del.status, 200, del.text);
  assert.equal((await get('conns', {})).json.folders[0].empty, true);
  const bad = await op('saveConn', { id: '', label: 'X', engine: 'mysql', host: 'a b;rm', port: 'x', user: 'u' });
  assert.notEqual(bad.status, 200);
});

test('albero, dati, struttura e query con conferma', async t => {
  if (!db) return t.skip('mysqld non installato');
  const s = await op('saveConn', { id: '', label: 'Shop', engine: 'mysql', host: '127.0.0.1', port: String(db.port), user: 'devdock', password: 'devdock-pass', database: 'app' });
  assert.equal(s.status, 200, s.text);
  const conn = s.json.ui.set.conn;
  const v = (await get('view', { conn })).json;
  assert.ok(v.tree.some(x => x.db && x.name === 'app' && x.open), JSON.stringify(v.tree));
  assert.ok(v.tree.some(x => x.table && x.name === 'clienti' && x.dbName === 'app'));
  const run = sql => op('run', { conn, db: 'app', sql });
  // le modifiche chiedono conferma, poi vanno con il token
  const w = (await run("insert into clienti (nome, note) values ('Neri', null)")).json.ui;
  assert.equal(w.confirm.variant, 'danger');
  assert.equal(w.then.body.sql, "insert into clienti (nome, note) values ('Neri', null)");
  assert.ok(w.then.body.confirm);
  assert.equal((await op('run', w.then.body)).status, 200);
  assert.deepEqual((await get('result', { conn })).json, { message: true, count: 1 });
  await run('select id, nome, note from clienti order by id');
  const r = (await get('result', { conn })).json;
  assert.deepEqual(r.head[0].cells.map(c => c.v), ['id', 'nome', 'note']);
  const last = r.rows[r.rows.length - 1].cells;
  assert.deepEqual([last[1].v, last[2]], ['Neri', { v: 'NULL', null: true }]);
  assert.equal(r.grid, true);
  // una query sbagliata resta nel risultato, non come errore della chiamata
  assert.equal((await run('select * from tabella_che_non_esiste')).status, 200);
  assert.equal((await get('result', { conn })).json.failed, true);
  // dati a pagine e struttura
  const d = (await get('data', { conn, db: 'app', table: 'clienti', page: 1, size: 50 })).json;
  assert.equal(d.from, 1);
  assert.equal(d.to, d.rows.length);
  assert.equal(d.prev, false);
  assert.ok(d.head[0].cells.some(c => c.v === 'nome'));
  const st = (await get('view', { conn, db: 'app', table: 'clienti' })).json;
  assert.ok(st.columns.some(c => c.name === 'id' && c.pk));
  assert.ok(st.indexes.some(i => i.name === 'PRIMARY' && i.unique));
  // aprire e chiudere un database
  await op('toggleDb', { conn, db: 'app', open: true });
  assert.ok((await get('view', { conn })).json.tree.some(x => x.db && x.name === 'app' && !x.open));
  assert.equal((await op('testConn', { conn })).status, 200);
});
