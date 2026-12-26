// Interfaccia nativa: vault bloccato, connessioni e cartelle dalle finestre, e, con un server
// (MONGO_URL=mongodb://127.0.0.1:27017), documenti, shell con la conferma, indici e struttura
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const kit = require('../../testkit');
if (kit.missing) { test('mongo-client native', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
const URL_ = process.env.MONGO_URL;
let srv;
before(async () => { srv = await startServer({ projects: [{ id: 'shop', label: 'Shop', path: tmpDir() }] }, { install: [EXT] }); });
after(() => srv?.stop());

const get = async (p, q = {}) => (await srv.request('GET', `/api/ext/mongo-client/native/${p}?` + new URLSearchParams(q))).json;
const op = (name, body = {}) => srv.request('POST', `/api/ext/mongo-client/native/${name}`, { body });
// le modifiche: anteprima con il token, poi la stessa chiamata del `then`
async function confirmed(name, body) {
  const r = await op(name, body);
  assert.equal(r.status, 200, JSON.stringify(r.json));
  assert.ok(r.json.ui.confirm, JSON.stringify(r.json));
  const t = r.json.ui.then;
  const done = await srv.request('POST', `/api/ext/mongo-client${t.path.replace(':op', t.params.op)}`, { body: t.body });
  assert.equal(done.status, 200, JSON.stringify(done.json));
  return { preview: r.json.ui.confirm, done: done.json };
}

test('vault bloccato, poi connessioni e cartelle', async () => {
  assert.equal((await get('conns')).locked, true);
  assert.equal((await op('newConn')).status, 423);
  assert.equal((await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-mongo' } })).status, 200);
  let c = await get('conns');
  assert.equal(c.locked, false);
  assert.equal(c.none, true);
  const n = await op('newConn');
  assert.equal(n.json.ui.open, 'conn');
  assert.equal(n.json.ui.set.cHost, '127.0.0.1');
  assert.equal((await op('saveFolder', { label: 'Clienti' })).status, 200);
  const folder = (await get('options')).folders.find(f => f.label === 'Clienti').value;
  const r = await op('saveConn', { label: 'Mongo locale', mode: URL_ ? 'uri' : 'fields', uri: URL_ || '', host: '127.0.0.1', port: '27017',
    user: '', password: '', folder, project: 'shop' });
  assert.equal(r.status, 200, JSON.stringify(r.json));
  assert.equal(r.json.ui.set.conn, 'mongo-locale');
  c = await get('conns');
  assert.equal(c.groups[0].label, 'Clienti');
  assert.equal(c.groups[0].conns[0].id, 'mongo-locale');
  const e = await op('editConn', { conn: 'mongo-locale' });
  assert.equal(e.json.ui.set.cLabel, 'Mongo locale');
  assert.equal(e.json.ui.set.cEdit, true);
  // un secondo nome uguale prende un identificativo nuovo
  const again = await op('saveConn', { label: 'Mongo locale', mode: 'fields', host: '127.0.0.1', port: '27017' });
  assert.equal(again.json.ui.set.conn, 'mongo-locale-2');
  assert.equal((await op('deleteConn', { conn: 'mongo-locale-2' })).status, 200);
  const w = await get('widget', { project: 'shop' });
  assert.deepEqual(w.rows.map(x => x.id), ['mongo-locale']);
  assert.equal((await op('shell', { conn: 'mongo-locale', code: ' ' })).status, 400);
});

test('documenti, shell, indici e struttura', { skip: !URL_ && 'MONGO_URL non impostato' }, async () => {
  const conn = 'mongo-locale';
  const C = { conn, db: 'kelbo_native_test', coll: 'clienti' };
  await srv.request('POST', `/api/ext/mongo-client/connections/${conn}/shell`, { body: { code: 'db.getSiblingDB("kelbo_native_test").dropDatabase()' } }).then(async r => {
    if (r.status === 428) await srv.request('POST', `/api/ext/mongo-client/connections/${conn}/shell`, { body: { code: 'db.getSiblingDB("kelbo_native_test").dropDatabase()', token: r.json.token } });
  });
  // inserimento dalla finestra del documento (array: insertMany)
  const ins = await confirmed('saveDoc', { ...C, new: true, text: '[{"nome":"Anna","eta":30},{"nome":"Bruno","eta":41,"tag":["vip"]}]' });
  assert.match(ins.preview.code, /insertMany/);
  assert.equal(ins.done.ui.toast.text.key, 'done.inserted');
  const v = await get('view', C);
  const db = v.databases.find(d => d.name === 'kelbo_native_test');
  assert.equal(db.open, true);
  assert.equal(db.collections[0].name, 'clienti');
  let d = await get('docs', { ...C, filter: '{"eta":{"$gt":35}}', limit: '25' });
  assert.equal(d.rows.length, 1);
  assert.match(d.rows[0].summary, /Bruno/);
  assert.match(d.rows[0].id, /ObjectId/);
  assert.equal(d.total, '1');
  const bad = await get('docs', { ...C, filter: '{nope' });
  assert.equal(bad.error.code, 'mongo-client.json_invalid');
  // modifica: il testo del documento, poi replaceOne
  const open = await op('openDoc', { ...C, i: 0, filter: '{"eta":{"$gt":35}}', limit: '25', skip: 0 });
  const doc = JSON.parse(open.json.ui.set.docText);
  assert.equal(doc.nome, 'Bruno');
  doc.eta = 42;
  const rep = await confirmed('saveDoc', { ...C, id: open.json.ui.set.docId, text: JSON.stringify(doc) });
  assert.match(rep.preview.code, /replaceOne/);
  d = await get('docs', { ...C, filter: '{"eta":42}' });
  assert.equal(d.rows.length, 1);
  // shell: lettura subito, scrittura con la conferma
  let s = await op('shell', { ...C, code: 'db.clienti.find({}).sort({ eta: 1 })', limit: '100' });
  assert.equal(s.status, 200);
  let res = await get('result', { conn });
  assert.equal(res.count, 2);
  assert.match(res.text, /Anna[\s\S]*Bruno/);
  const w = await confirmed('shell', { ...C, code: 'db.clienti.deleteMany({ eta: { $lt: 35 } })' });
  assert.match(w.preview.code, /deleteMany/);
  res = await get('result', { conn });
  assert.equal(res.write, true);
  s = await op('shell', { ...C, code: 'db.clienti.find({ $bad: 1 })' });
  res = await get('result', { conn });
  assert.equal(res.failed, true);
  const h = await op('history', { conn });
  assert.match(h.json.ui.set.history[0].code, /deleteMany/);
  s = await op('shell', { conn, db: '', code: 'use kelbo_native_test' });
  assert.equal(s.json.ui.set.db, 'kelbo_native_test');
  // indici e struttura
  const ix = await confirmed('createIndex', { ...C, keys: '{"nome":1}', unique: true });
  assert.equal(ix.done.ui.toast.text.key, 'done.indexCreated');
  const list = await get('indexes', C);
  assert.deepEqual(list.rows.map(r => r.name), ['_id_', 'nome_1']);
  assert.equal(list.rows[1].flags, 'unique');
  await confirmed('dropIndex', { ...C, name: 'nome_1' });
  const st = await get('structure', C);
  assert.ok(st.fields.some(f => f.path === 'tag'));
  assert.equal(st.count, '1');
  const drop = await confirmed('dropCollection', C);
  assert.equal(drop.done.ui.set.coll, '');
  const t = await op('testConn', { conn });
  assert.equal(t.json.ui.toast.text.key, 'menu.testOk');
  assert.equal((await get('widget', { project: 'shop' })).rows[0].ok, true);
});
