const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { startServer, tmpDir, makeRepo } = require('../../testkit');

let srv, projectDir;
before(async () => {
  projectDir = makeRepo(path.join(tmpDir(), 'app'), {
    scripts: { hello: 'echo ciao-devdock', serve: 'node -e "setTimeout(()=>{},30000)"' },
    dependencies: { 'left-pad': '1.0.0' },
  });
  srv = await startServer({ groups: [], servers: [], projects: [{ id: 'app', label: 'App', path: projectDir }] });
});
after(() => srv.stop());

const start = script => srv.request('POST', '/api/ext/npm/projects/app/run', { body: { script } });
const sleep = ms => new Promise(r => setTimeout(r, ms));

test('package.json del progetto', async () => {
  const r = await srv.request('GET', '/api/ext/npm/projects/app/package');
  assert.deepEqual(Object.keys(r.json.scripts), ['hello', 'serve']);
});

test('solo script definiti in package.json', async () => {
  for (const script of ['--foo', 'constructor', 'hello; rm -rf /', '']) {
    assert.equal((await start(script)).status, 400, `atteso 400 per ${JSON.stringify(script)}`);
  }
});

test('esecuzione di uno script con log ed exit code', async () => {
  const r = await start('hello');
  assert.equal(r.status, 200);
  let logs;
  for (let i = 0; i < 50; i++) {
    logs = (await srv.request('GET', `/api/ext/npm/processes/${r.json.id}/logs`)).json;
    if (!logs.running) break;
    await sleep(100);
  }
  assert.equal(logs.exitCode, 0);
  assert.match(logs.logs.map(l => l.text).join(''), /ciao-devdock/);

  // stream SSE di un processo terminato: storico + exit
  const stream = await srv.request('GET', `/api/ext/npm/processes/${r.json.id}/stream`);
  assert.equal(stream.events[0].type, 'history');
  assert.match(stream.events[0].data, /ciao-devdock/);
  assert.equal(stream.events.at(-1).type, 'exit');
  // ogni evento di output porta l'id dell'ultima riga: riconnettendosi con Last-Event-ID
  // si riceve solo il seguito (qui nulla, solo exit), con un id non valido di nuovo tutto lo storico
  const lastId = [...stream.text.matchAll(/^id: (\d+)$/gm)].at(-1)?.[1];
  assert.ok(lastId, 'id SSE presente');
  const resumed = await srv.request('GET', `/api/ext/npm/processes/${r.json.id}/stream`, { headers: { 'Last-Event-ID': lastId } });
  assert.deepEqual(resumed.events.map(e => e.type), ['exit']);
  const fromStart = await srv.request('GET', `/api/ext/npm/processes/${r.json.id}/stream`, { headers: { 'Last-Event-ID': '0' } });
  assert.equal(fromStart.events[0].type, 'stdout');
  assert.match(fromStart.events[0].data, /ciao-devdock/);
  const invalid = await srv.request('GET', `/api/ext/npm/processes/${r.json.id}/stream`, { headers: { 'Last-Event-ID': 'x' } });
  assert.equal(invalid.events[0].type, 'history');
  assert.equal((await srv.request('DELETE', `/api/ext/npm/processes/${r.json.id}/dismiss`)).status, 200);
});

test('il riavvio non segna come terminato il processo nuovo', async () => {
  const { json } = await start('serve');
  await sleep(500);
  assert.equal((await srv.request('POST', `/api/ext/npm/processes/${json.id}/restart`, { body: {} })).status, 200);
  await sleep(800);
  const list = (await srv.request('GET', '/api/ext/npm/processes')).json;
  assert.equal(list.find(p => p.id === json.id).running, true);
  assert.equal((await srv.request('DELETE', `/api/ext/npm/processes/${json.id}`)).status, 200);
});

test('npm update solo per pacchetti dichiarati', async () => {
  for (const pkg of ['--global', 'express', '../x']) {
    const r = await srv.request('POST', '/api/ext/npm/projects/app/update', { body: { package: pkg } });
    assert.equal(r.status, 400, `atteso 400 per ${pkg}`);
  }
});

test('installed-versions ignora nomi non validi', async () => {
  const r = await srv.request('POST', '/api/ext/npm/projects/app/installed-versions', { body: { packages: ['../../../../etc', 'left-pad'] } });
  assert.deepEqual(r.json, { 'left-pad': null });
});

test('host di add-on: punto script-actions (pulsanti sulla riga di uno script)', async () => {
  const npm = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'npm');
  assert.deepEqual(npm.addonPoints.map(p => p.id), ['script-actions']);
  const [major, minor] = npm.version.split('.').map(Number);
  assert.ok(major === 1 && minor >= 1, npm.version);
});

test('vista nativa: progetti, script con il processo, dipendenze, log e risposte ui', async () => {
  const list = (await srv.request('GET', '/api/ext/npm/native/projects')).json;
  assert.ok(list.some(p => p.id === 'app'));
  const r = await start('serve');
  assert.equal(r.json.ui.open, 'logs');
  assert.equal(r.json.ui.set.logName, 'npm run serve');
  await sleep(300);
  const v = (await srv.request('GET', '/api/ext/npm/projects/app/view')).json;
  assert.deepEqual(v.scripts.map(s => s.name), ['install', 'hello', 'serve']);
  const serve = v.scripts.find(s => s.name === 'serve');
  assert.equal(serve.proc.running, true);
  assert.equal(serve.proc.label, 'npm run serve');
  assert.equal(v.deps[0].name, 'left-pad');
  assert.equal(v.outdated, null);
  const log = (await srv.request('GET', `/api/ext/npm/processes/${r.json.id}/log-text`)).json;
  assert.equal(log.running, true);
  assert.equal(log.process.script, 'serve');
  const stop = await srv.request('DELETE', `/api/ext/npm/processes/${r.json.id}`);
  assert.equal(stop.json.ui.toast.text.key, 'toast.stopped');
  const w = (await srv.request('GET', '/api/ext/npm/projects/app/widget')).json;
  assert.ok(w.ranked.some(s => s.name === 'serve' && s.count >= 1));
  // senza server dei tunnel configurati: nessuna riga, nessun tunnel collegato
  const tn = (await srv.request('GET', '/api/ext/npm/projects/app/tunnels-view')).json;
  assert.deepEqual([tn.rows, tn.count], [[], 0]);
});
