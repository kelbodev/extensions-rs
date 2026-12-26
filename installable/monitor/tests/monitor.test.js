// Monitor: estensione solo frontend; si carica, serve i suoi file, traduzioni complete. Le API che
// usa (/processes, stream, restart, run) sono quelle di npm, controllate qui con un processo vero
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const kit = require('../../testkit');
// in Rust: Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('monitor', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, makeRepo, i18nProblems } = kit;

const DIR = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));
let srv;
before(async () => {
  const repo = makeRepo(path.join(tmpDir(), 'app'), { scripts: { hello: 'node -e "console.log(\'ciao\')"' } });
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: repo }] }, { install: [DIR] });
});
after(() => srv?.stop());

test('traduzioni complete e coerenti', () => {
  assert.deepEqual(i18nProblems(DIR), []);
});

test('caricata e file serviti', async () => {
  const ext = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'monitor');
  // senza l'estensione Script: avviso sulla dipendenza opzionale, il resto funziona
  assert.ok(['ok', 'warning'].includes(ext.state), ext.error);
  assert.equal((await srv.request('GET', '/ext/monitor/ui.json')).status, 200);
});

test('sezione nativa: riquadri, output, griglia, layout', async () => {
  const run = (await srv.request('POST', '/api/ext/npm/projects/app/run', { body: { script: 'hello' } })).json;
  const op = (name, body = {}) => srv.request('POST', `/api/ext/monitor/native/${name}`, { body });
  const view = async () => (await srv.request('GET', '/api/ext/monitor/native/view')).json;
  let v;
  for (let i = 0; i < 100; i++) {
    v = await view();
    const it = v.groups?.[0]?.items?.[0];
    if (it && it.tone !== 'success') break;
    await new Promise(r => setTimeout(r, 100));
  }
  assert.equal(v.sources, true);
  const item = v.groups[0].items[0];
  assert.deepEqual([v.groups[0].project, item.label, item.on], ['App', 'npm run hello', false]);
  const t = await op('toggle', { key: item.key });
  assert.deepEqual(t.json.ui.reload, ['view']);
  v = await view();
  assert.equal(v.count, 1);
  const pane = v.rows[0].panes[0];
  assert.equal(pane.running, false);
  assert.match(pane.text, /ciao/);
  assert.equal(pane.canRun, true);
  // pulisci: l'output di prima non si mostra più
  await op('clear', { key: item.key });
  assert.doesNotMatch((await view()).rows[0].panes[0].text, /ciao/);
  // griglia
  assert.equal((await op('grid', { grid: 7 })).status, 400);
  await op('grid', { grid: 3 });
  assert.equal((await view()).grid, 3);
  // salva come layout, poi chiudi tutto e riapri il layout
  const s = await op('saveLayoutAs', { name: 'Prova' });
  assert.equal(s.status, 200, s.text);
  assert.equal(s.json.ui.toast.text.key, 'layouts.saved');
  v = await view();
  assert.equal(v.hasLayout, true);
  assert.equal(v.changed, false);
  const id = v.layout;
  await op('closeAll');
  assert.equal((await view()).count, 0);
  await op('layout', { id });
  v = await view();
  assert.deepEqual([v.count, v.grid], [1, 3]);
  // avvia di nuovo dal riquadro
  const r = await op('run', { key: item.key });
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.ui.toast.text.key, 'toast.started');
  await op('deleteLayout');
  assert.equal((await view()).hasLayout, false);
  assert.ok(run.id);
});

test('API di npm usate dai riquadri: elenco, stream, riavvio dopo la fine', async () => {
  const run = (await srv.request('POST', '/api/ext/npm/projects/app/run', { body: { script: 'hello' } })).json;
  let list;
  for (let i = 0; i < 100; i++) {
    list = (await srv.request('GET', '/api/ext/npm/processes')).json;
    if (list.find(p => p.id === run.id && !p.running)) break;
    await new Promise(r => setTimeout(r, 100));
  }
  const p = list.find(x => x.id === run.id);
  assert.deepEqual([p.projectId, p.script, p.running, p.exitCode], ['app', 'hello', false, 0]);
  const stream = await srv.request('GET', `/api/ext/npm/processes/${run.id}/stream`);
  assert.match(stream.text, /"type":"history"[\s\S]*ciao[\s\S]*"type":"exit"/);
  // "avvia di nuovo" su un processo terminato: stesso id, di nuovo in esecuzione
  const r = await srv.request('POST', `/api/ext/npm/processes/${run.id}/restart`, { body: {} });
  assert.equal(r.status, 200, r.text);
});
