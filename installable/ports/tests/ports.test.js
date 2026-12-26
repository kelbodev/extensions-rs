// Porte in uso: elenco con il processo, collegamento agli script npm, arresto
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const kit = require('../../testkit');
// in Rust: Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('ports', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, makeRepo } = kit;

// l'estensione sotto test, installata nel Kelbo di prova (JS_BASELINE: la versione JavaScript)
const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));

const listenScript = port => `require('http').createServer((q, r) => r.end('ok')).listen(${port}, '127.0.0.1')`;
const freePort = () => new Promise(r => { const s = require('net').createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => r(port)); }); });
const wait = ms => new Promise(r => setTimeout(r, ms));
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };

let srv, repo, npmPort;
before(async () => {
  npmPort = await freePort();
  repo = makeRepo(path.join(tmpDir(), 'web'), { scripts: { serve: `node -e "${listenScript(npmPort)}"` } });
  srv = await startServer({ groups: [], servers: [], projects: [{ id: 'web', label: 'Web', path: repo }] }, { install: [EXT] });
});
after(() => srv?.stop());

const list = async () => (await srv.request('GET', '/api/ext/ports/list')).json.ports;
async function waitPort(port) {
  for (let i = 0; i < 50; i++) { const p = (await list()).find(x => x.port === port); if (p) return p; await wait(100); }
  return null;
}

test('porta di un processo qualsiasi: trovata e fermata', { skip: process.platform === 'win32' }, async () => {
  const port = await freePort();
  const child = spawn(process.execPath, ['-e', listenScript(port)], { stdio: 'ignore' });
  try {
    const p = await waitPort(port);
    assert.ok(p, 'porta in elenco');
    assert.equal(p.pid, child.pid);
    assert.equal(p.own, true);
    assert.equal(p.owner, null);
    assert.equal(p.canStop, true);
    assert.match(p.command, /createServer/);
    const r = await srv.request('POST', '/api/ext/ports/stop', { body: { port, pid: child.pid } });
    assert.deepEqual(r.json, {
      ok: true, via: 'signal', force: false, freed: true,
      ui: { toast: { text: { key: 'stopped.signal', params: { port: String(port) } }, kind: 'success' }, reload: ['list'] },
    });
    for (let i = 0; i < 30 && alive(child.pid); i++) await wait(100);
    assert.equal(alive(child.pid), false);
  } finally { if (alive(child.pid)) child.kill('SIGKILL'); }
});

test('porta di uno script npm avviato da Kelbo: fermata tramite npm', { skip: process.platform === 'win32' }, async () => {
  await srv.request('POST', '/api/ext/npm/projects/web/run', { body: { script: 'serve' } });
  const p = await waitPort(npmPort);
  assert.ok(p);
  assert.equal(p.owner.type, 'npm');
  assert.equal(p.owner.label, 'Web — serve');
  // il widget del progetto: la porta dello script, con il nome breve
  const w = (await srv.request('GET', '/api/ext/ports/projects/web/ports')).json.ports;
  assert.deepEqual(w.map(x => [x.port, x.ownerShort]), [[npmPort, 'serve']]);
  assert.deepEqual((await srv.request('GET', '/api/ext/ports/projects/altro/ports')).json.ports, []);
  const r = await srv.request('POST', '/api/ext/ports/stop', { body: { port: npmPort, pid: p.pid } });
  assert.equal(r.json.via, 'npm');
  assert.deepEqual((await srv.request('GET', '/api/ext/npm/processes')).json, []);
  for (let i = 0; i < 30 && alive(p.pid); i++) await wait(100);
  assert.equal(alive(p.pid), false);
});

test('Kelbo stesso e porte non più in ascolto non si fermano', async () => {
  const me = (await list()).find(x => x.port === srv.port);
  assert.equal(me.owner.type, 'kelbo');
  assert.equal(me.canStop, false);
  let r = await srv.request('POST', '/api/ext/ports/stop', { body: { port: srv.port, pid: me.pid } });
  assert.equal(r.json.code, 'ports.self');
  r = await srv.request('POST', '/api/ext/ports/stop', { body: { port: 1, pid: 999999 } });
  assert.equal(r.status, 404);
  assert.equal(r.json.code, 'ports.not_listening');
});

test('processo che ignora SIGTERM: "Ferma" non libera la porta, "Forza chiusura" sì', { skip: process.platform === 'win32' }, async () => {
  const port = await freePort();
  const child = spawn(process.execPath, ['-e', `process.on('SIGTERM', () => {}); ${listenScript(port)}`], { stdio: 'ignore' });
  try {
    const p = await waitPort(port);
    assert.ok(p);
    let r = await srv.request('POST', '/api/ext/ports/stop', { body: { port, pid: child.pid } });
    assert.equal(r.json.freed, false);
    // la seconda domanda la decide il backend: forzare, con la stessa chiamata e force
    assert.equal(r.json.ui.confirm.title.key, 'stillListening');
    assert.deepEqual(r.json.ui.then, { method: 'POST', path: '/stop', body: { port, pid: child.pid, force: true } });
    assert.equal(alive(child.pid), true);
    r = await srv.request('POST', '/api/ext/ports/stop', { body: { port, pid: child.pid, force: true } });
    assert.deepEqual([r.json.force, r.json.freed], [true, true]);
    assert.equal(r.json.ui.toast.detail, 'forced');
    for (let i = 0; i < 30 && alive(child.pid); i++) await wait(100);
    assert.equal(alive(child.pid), false);
  } finally { if (alive(child.pid)) child.kill('SIGKILL'); }
});
