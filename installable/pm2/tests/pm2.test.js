const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const kit = require('../../testkit');
// in Rust: Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('pm2', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, makeRepo } = kit;

// l'estensione sotto test, installata nel Kelbo di prova (JS_BASELINE: la versione JavaScript)
const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));

let srv;
before(async () => {
  const projectDir = makeRepo(path.join(tmpDir(), 'app'), { scripts: { hello: 'echo ciao' } });
  srv = await startServer({ groups: [], servers: [], projects: [{ id: 'app', label: 'App', path: projectDir }] }, { install: [EXT] });
});
after(() => srv.stop());

test('estensione pm2 caricata come pulsante nell\'header, sezione nativa', async () => {
  const pm2 = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'pm2');
  assert.equal(pm2.state, 'ok');
  assert.equal(pm2.position, 'header');
  assert.deepEqual(pm2.frontend, { ui: 'ui.json' }); // sezione nativa
  assert.equal((await srv.request('GET', '/ext/pm2/server.js')).status, 404);
});

test('azioni e nomi validati, nessun crash senza pm2', async () => {
  const action = body => srv.request('POST', '/api/ext/pm2/action', { body });
  assert.equal((await action({ action: 'kill', target: 'x' })).status, 400);
  assert.equal((await action({ action: 'stop', target: '--help' })).status, 400);
  assert.equal((await action({ action: 'start', projectId: 'app', script: 'nope' })).status, 400);
  assert.equal((await srv.request('GET', '/api/ext/pm2/logs?name=-x')).status, 400);
  assert.equal((await srv.request('GET', '/api/ext/pm2/logs-text?name=-x')).status, 400);
  await action({ action: 'stop', target: 'app-1' }); // con o senza pm2 non deve far cadere il server
  assert.equal((await srv.request('GET', '/api/ext/pm2/list')).status, 200);
});

test('con pm2 installato: lista e azioni (pm2 finto nel PATH)', async () => {
  const fs = require('fs');
  const bin = tmpDir('kelbo-pm2-');
  const log = path.join(bin, 'calls.log');
  fs.writeFileSync(path.join(bin, 'pm2'), `#!/bin/sh
echo "$@" >> "${log}"
if [ "$1" = "jlist" ]; then
  echo '[{"pm_id":0,"name":"api","pid":123,"monit":{"cpu":1,"memory":52428800},"pm2_env":{"status":"online","restart_time":2}}]'
fi
`, { mode: 0o755 });
  const fake = await startServer({ groups: [], servers: [], projects: [] }, { install: [EXT], env: { PATH: `${bin}:${process.env.PATH}` } });
  try {
    const list = (await fake.request('GET', '/api/ext/pm2/list')).json;
    assert.deepEqual(list, [{ id: 0, name: 'api', status: 'online', pid: 123, cpu: 1, memory: 52428800, restarts: 2 }]);
    const r = await fake.request('POST', '/api/ext/pm2/action', { body: { action: 'restart', target: 'api' } });
    assert.equal(r.status, 200);
    assert.match(fs.readFileSync(log, 'utf8'), /^restart api$/m);
    assert.equal(r.json.ui.toast.text.key, 'done');
    assert.deepEqual(r.json.ui.reload, ['view']);
    // la vista nativa: conteggi e valori da mostrare
    const v = (await fake.request('GET', '/api/ext/pm2/view?lang=it')).json;
    assert.equal(v.installed, true);
    assert.deepEqual([v.online, v.stopped, v.errored], [1, 0, 0]);
    assert.deepEqual(v.processes[0], { id: 0, name: 'api', status: 'online', tone: 'success', online: true, pid: '123', cpuText: '1,0%', memText: '50,0 MB', restarts: 2 });
    assert.equal((await fake.request('GET', '/api/ext/pm2/logs-text?name=api')).status, 200);
    assert.match(fs.readFileSync(log, 'utf8'), /^logs api --lines 200 --nostream --raw$/m);
  } finally {
    await fake.stop();
  }
});
