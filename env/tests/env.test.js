// File .env: confronto con il modello, lettura e modifica (il parser ha i suoi test in src/dotenv.rs)
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { startServer, tmpDir } = require('../../testkit');

let srv, proj;
before(async () => {
  proj = path.join(tmpDir(), 'app');
  fs.mkdirSync(proj);
  fs.writeFileSync(path.join(proj, 'package.json'), '{}');
  fs.writeFileSync(path.join(proj, '.env.example'), '# modello\nAPP_NAME=app\nDB_HOST=localhost\nDB_PASSWORD=\n');
  fs.writeFileSync(path.join(proj, '.env'), '# locale\nAPP_NAME=app\nDB_PASSWORD=segreto-locale\nEXTRA=1\n');
  srv = await startServer({ groups: [], servers: [], projects: [{ id: 'app', label: 'App', path: proj }] });
});
after(() => srv?.stop());

const api = (m, p, body) => srv.request(m, `/api/ext/env${p}`, body !== undefined ? { body } : {});

test('confronto con il modello, senza valori', async () => {
  const list = (await api('GET', '/projects')).json;
  assert.deepEqual(list[0], { id: 'app', label: 'App', files: ['.env', '.env.example'], template: '.env.example', issues: 1 });
  const o = (await api('GET', '/projects/app')).json;
  const env = o.files.find(f => f.name === '.env');
  assert.deepEqual([env.missing, env.extra], [['DB_HOST'], ['EXTRA']]);
  assert.deepEqual(o.files.find(f => f.name === '.env.example').empty, ['DB_PASSWORD']);
  assert.doesNotMatch(JSON.stringify(o), /segreto-locale/);
  const v = await api('GET', '/projects/app/files/.env/value?key=DB_PASSWORD');
  assert.equal(v.json.value, 'segreto-locale');
  assert.equal((await api('GET', '/projects/app/files/..%2Fpackage.json/value?key=x')).status, 400);
  assert.doesNotMatch(fs.readFileSync(srv.configPath, 'utf8'), /segreto-locale/);
});

test('modifica con controllo di versione, chiavi mancanti dal modello, nuovo file', async () => {
  let o = (await api('GET', '/projects/app')).json;
  const version = o.files.find(f => f.name === '.env').version;
  let r = await api('PUT', '/projects/app/files/.env', { version, changes: [{ op: 'set', key: 'APP_NAME', value: 'devdock app' }] });
  assert.equal(r.status, 200, r.text);
  assert.equal(fs.readFileSync(path.join(proj, '.env'), 'utf8'), '# locale\nAPP_NAME="devdock app"\nDB_PASSWORD=segreto-locale\nEXTRA=1\n');
  // versione vecchia: il file è cambiato nel frattempo
  r = await api('PUT', '/projects/app/files/.env', { version, changes: [{ op: 'delete', key: 'EXTRA' }] });
  assert.equal(r.status, 409);
  assert.equal(r.json.code, 'env.file_changed');

  o = (await api('GET', '/projects/app')).json;
  r = await api('POST', '/projects/app/files/.env/add-missing', { version: o.files.find(f => f.name === '.env').version });
  assert.deepEqual(r.json.added, ['DB_HOST']);
  assert.match(fs.readFileSync(path.join(proj, '.env'), 'utf8'), /\nDB_HOST=localhost\n$/);
  assert.equal(r.json.issues, 0);

  r = await api('POST', '/projects/app/files', { name: '.env.local' });
  assert.equal(r.status, 200);
  assert.equal(fs.readFileSync(path.join(proj, '.env.local'), 'utf8'), fs.readFileSync(path.join(proj, '.env.example'), 'utf8'));
  assert.equal((await api('POST', '/projects/app/files', { name: '.env.local' })).json.code, 'env.file_exists');
  assert.equal((await api('POST', '/projects/app/files', { name: 'config.json' })).json.code, 'env.file_invalid');
});

test('sezione nativa: righe e celle, finestre e messaggi decisi dal backend', async () => {
  let o = (await api('GET', '/projects/app')).json;
  assert.equal(o.label, 'App');
  assert.deepEqual(o.columns.map(c => [c.name, c.template]), [['.env', false], ['.env.example', true], ['.env.local', false]]);
  const extra = o.rows.find(r => r.key === 'EXTRA');
  assert.equal(extra.extra, true);
  assert.deepEqual(extra.cells.map(c => c.state), ['value', 'none', 'none']);
  assert.equal(o.suggested, '.env.local');
  assert.doesNotMatch(JSON.stringify(o), /segreto-locale/);

  let r = (await api('GET', '/projects/app/files/.env/value?key=DB_PASSWORD&for=show')).json;
  assert.deepEqual(r.ui, { set: { shown: '.env\nDB_PASSWORD', shownValue: 'segreto-locale' } });
  r = (await api('GET', '/projects/app/files/.env/value?key=APP_NAME&for=edit')).json;
  assert.equal(r.ui.open, 'edit');
  assert.equal(r.ui.set.dlgOld, 'APP_NAME');

  // rinomina e valore dalla finestra
  r = await api('PUT', '/projects/app/files/.env', { version: r.ui.set.dlgVersion, key: 'APP_TITLE', old: 'APP_NAME', value: 'nuovo' });
  assert.equal(r.status, 200);
  assert.equal(r.json.ui.toast.text.key, 'saved');
  assert.match(fs.readFileSync(path.join(proj, '.env'), 'utf8'), /^APP_TITLE=nuovo$/m);
  o = (await api('GET', '/projects/app')).json;
  const version = o.columns[0].version;
  assert.equal((await api('PUT', '/projects/app/files/.env', { version, key: ' ', value: 'x' })).json.code, 'env.key_required');

  r = (await api('GET', '/projects/app/files/.env/from-template?key=APP_NAME')).json;
  assert.deepEqual([r.ui.open, r.ui.set.dlgKey, r.ui.set.dlgValue, r.ui.set.dlgOld], ['add', 'APP_NAME', 'app', '']);

  r = await api('PUT', '/projects/app/files/.env', { version, delete: 'EXTRA' });
  assert.equal(r.json.ui.toast.text.key, 'deleted');
  assert.doesNotMatch(fs.readFileSync(path.join(proj, '.env'), 'utf8'), /EXTRA/);
});
