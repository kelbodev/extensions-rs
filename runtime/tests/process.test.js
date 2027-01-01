// Contratto di processo (M7 di core-rs): un'estensione installata scritta in Rust, eseguibile a
// parte (runtime/examples/demo.rs), avviata da Kelbo 3. Rotte, errori dal catalogo, risposte del
// gestore, sezione di config con le sue regole, progetti, eventi, stream SSE, download (anche
// interrotto), strumento MCP, servizio usato da un'estensione JavaScript, provider servito
// dall'eseguibile e usato attraverso il core, crash e riavvio.
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const cp = require('child_process');
const fs = require('fs');
const http = require('http');
const path = require('path');
const { startServer, tmpDir, manifest, writeExtension, mcpClient, git } = require('../../testkit');

const ROOT = path.join(__dirname, '..', '..');
const EXE = process.platform === 'win32' ? 'kelbo-demo.exe' : 'kelbo-demo';
let srv, demoDir, built;
const api = (m, p, body) => srv.request(m, `/api/ext/demo-proc${p}`, body !== undefined ? { body } : {});

before(async () => {
  cp.execFileSync('cargo', ['build', '-q', '-p', 'kelbo-ext-process', '--example', 'demo'], { cwd: ROOT, stdio: 'inherit' });
  built = path.join(ROOT, 'target', 'debug', 'examples', process.platform === 'win32' ? 'demo.exe' : 'demo');
  const root = tmpDir('kelbo-proc-');
  const r = (method, p, handler, extra = {}) => ({ method, path: p, handler, ...extra });
  demoDir = writeExtension(root, 'demo-proc', {
    'setting.json': manifest('demo-proc', {
      kelbo: '>=3', kelbo3: '>=3.0.0-alpha.4',
      config: ['demoItems'],
      backend: {
        executable: 'kelbo-demo',
        routes: [
          r('GET', '/info', 'info'), r('POST', '/echo/:id', 'echo'), r('GET', '/items/:id', 'fail'),
          r('POST', '/confirm', 'confirm'), r('GET', '/items', 'items'), r('PUT', '/items', 'setItems'),
          r('POST', '/emit', 'emit'), r('POST', '/crash', 'crash'), r('GET', '/projects', 'projects'),
          r('GET', '/events', 'events', { stream: true }), r('GET', '/file', 'file', { download: true }),
          r('GET', '/provider', 'useProvider'), r('POST', '/provider/start', 'startProvider'),
          r('POST', '/provider/stop', 'stopProvider'), r('GET', '/provider/seen', 'seen'), r('GET', '/mcp', 'mcp'),
        ],
      },
      provides: [{ capability: 'demo-cap', id: 'demo', title: { it: 'Prova', en: 'Demo' }, handler: 'demo' }],
      projectTraits: [{ id: 'demo-trait', label: { it: 'Prova', en: 'Demo' }, files: ['demo.txt'], detect: true }],
      mcp: { tools: [{ name: 'twice', handler: 'twice', description: 'Double a number', inputSchema: { type: 'object', properties: { n: { type: 'number' } } } }] },
    }),
    'i18n/it.json': { 'errors.items_invalid': 'Elenco non valido', 'errors.item_missing': 'Elemento {id} mancante' },
    'i18n/en.json': { 'errors.items_invalid': 'Invalid list', 'errors.item_missing': 'Item {id} missing' },
  });
  fs.mkdirSync(path.join(demoDir, 'bin'));
  fs.copyFileSync(built, path.join(demoDir, 'bin', EXE));
  fs.chmodSync(path.join(demoDir, 'bin', EXE), 0o755);
  // un'estensione JavaScript che usa il servizio di quella in Rust
  writeExtension(root, 'demo-user', {
    'setting.json': manifest('demo-user', {
      position: undefined, dependencies: [{ code: 'demo-proc', required: true }],
      backend: { module: 'server.js', routes: [{ method: 'GET', path: '/twice/:n', handler: 'twice' }] },
    }),
    'server.js': `module.exports = ctx => ({ handlers: { async twice(req, res) { res.json({ v: await ctx.require('demo-proc').twice(Number(req.params.n)) }); } } });`,
  });
  const project = tmpDir('kelbo-proc-project-');
  // demo.txt c'è in p2 (tratto rilevato) e in p3 come cartella (detectTrait dice di no)
  const p2 = tmpDir('kelbo-proc-p2-'), p3 = tmpDir('kelbo-proc-p3-');
  fs.writeFileSync(path.join(p2, 'demo.txt'), 'x');
  fs.mkdirSync(path.join(p3, 'demo.txt'));
  srv = await startServer({ projects: [{ id: 'p1', label: 'P1', path: project }, { id: 'p2', label: 'P2', path: p2 }, { id: 'p3', label: 'P3', path: p3 }] }, { install: [demoDir, path.join(root, 'demo-user')] });
});
after(() => srv?.stop());

test('avvio: lo stato dell\'estensione e il suo ctx', async () => {
  const ext = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'demo-proc');
  assert.equal(ext.state, 'ok', JSON.stringify(ext));
  const r = await api('GET', '/info');
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.code, 'demo-proc');
  assert.equal(r.json.dir, true, 'ctx.dir è la cartella dell\'estensione');
  assert.equal(r.json.dataDir, true);
  assert.equal(r.json.message, 'Elenco non valido', 'messaggi dal catalogo dell\'estensione');
  assert.deepEqual((await api('GET', '/projects')).json, ['p1', 'p2', 'p3']);
});

test('tratto rilevato dall\'eseguibile (detectTrait)', async () => {
  const list = (await srv.request('GET', '/api/core/projects')).json;
  const traits = id => list.projects.find(p => p.id === id).traitsFound;
  assert.ok(traits('p2').includes('demo-trait'), JSON.stringify(traits('p2')));
  assert.ok(!traits('p3').includes('demo-trait'));
  assert.ok(!traits('p1').includes('demo-trait'));
});

test('provider servito dall\'eseguibile: elenco, call, invoke con oggetti tenuti, errori', async () => {
  const r = await api('GET', '/provider');
  assert.equal(r.status, 200, r.text);
  const j = r.json;
  assert.deepEqual(j.providers, [{ id: 'demo', title: { it: 'Prova', en: 'Demo' }, extension: 'demo-proc', native: false }]);
  assert.deepEqual(j.call, { handler: 'demo', args: [1, 'a'] });
  assert.equal(j.missing, null, 'metodo che non c\'è');
  assert.deepEqual(j.failed, { status: 409, message: 'Elemento x mancante' }, 'errore con il catalogo del provider');
  assert.deepEqual(j.add, { ok: 6 });
  assert.deepEqual(j.name, { ok: 'demo' });
  assert.deepEqual(j.broken, { error: { db: { message: 'rotto', code: 'E1' } } });
  assert.deepEqual(j.absent, { missing: true });
  assert.equal(j.held, true);
  assert.deepEqual(j.steps, [{ done: false, value: 1 }, { done: false, value: 2 }, { done: false, value: 3 }, { done: true, value: null }]);
  assert.equal(j.dropped, true);
  assert.equal(j.other, null, 'provider che non c\'è: va a node-host, che non lo conosce');
});

test('provider servito: start, eventi e stop', async () => {
  let r = await api('POST', '/provider/start', {});
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json, { pid: 4242 });
  r = await api('POST', '/provider/stop', { force: true });
  assert.equal(r.status, 200, r.text);
  let seen = [];
  for (let i = 0; i < 40 && seen.length < 3; i++) {
    await new Promise(ok => setTimeout(ok, 50));
    seen = (await api('GET', '/provider/seen')).json;
  }
  assert.deepEqual(seen, [{ handle: 7, output: 'avvio ciao' }, { handle: 7, ready: true }, { handle: 7, exit: 9 }]);
  // fermato: un altro stop non manda niente
  await api('POST', '/provider/stop', {});
  await new Promise(ok => setTimeout(ok, 200));
  assert.equal((await api('GET', '/provider/seen')).json.length, 3);
});

test('rotte: parametri, errori dal catalogo, risposte del gestore', async () => {
  let r = await api('POST', '/echo/a%20b?x=1', { y: [1, 2] });
  assert.deepEqual(r.json, { params: { id: 'a b' }, query: { x: '1' }, body: { y: [1, 2] } });
  r = await api('GET', '/items/7');
  assert.equal(r.status, 404);
  assert.deepEqual(r.json, { error: 'Elemento 7 mancante', code: 'demo-proc.item_missing', params: { id: '7' }, hint: 'x' });
  r = await api('POST', '/confirm', {});
  assert.equal(r.status, 428);
  assert.deepEqual(r.json, { needsConfirmation: true, token: 't' });
});

test('ponte MCP per configurare un agente: comando, argomenti, nessun token', async () => {
  const r = await api('GET', '/mcp');
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.url, `http://127.0.0.1:${srv.port}/mcp`);
  assert.deepEqual(r.json.bridge.args, ['mcp']);
  assert.ok(require('fs').existsSync(r.json.bridge.command));
  assert.equal(r.json.bridge.env.KELBO_PORT, String(srv.port));
  assert.doesNotMatch(JSON.stringify(r.json), /token/i);
});

test('config: sezione dell\'estensione validata e normalizzata dal processo', async () => {
  assert.deepEqual((await api('GET', '/items')).json, []);
  let r = await api('PUT', '/items', { items: ['a', 'b'] });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json, ['a', 'b']);
  r = await api('PUT', '/items', { items: 'no' });
  assert.equal(r.status, 400);
  assert.equal(r.json.code, 'demo-proc.items_invalid');
  assert.deepEqual(JSON.parse(fs.readFileSync(srv.configPath, 'utf8')).demoItems, ['a', 'b']);
  // import: la normalizzazione del processo (spazi tolti), poi l'unione predefinita
  r = await srv.request('POST', '/api/core/config/import', { body: { mode: 'replace', config: { demoItems: [' c ', 'd'] } } });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual((await api('GET', '/items')).json, ['c', 'd']);
  r = await srv.request('POST', '/api/core/config/import', { body: { mode: 'replace', config: { demoItems: 'x' } } });
  assert.equal(r.status, 400, r.text);
  await api('PUT', '/items', { items: ['a', 'b'] });
});

test('eventi, stream SSE e download', async () => {
  const seen = [];
  const req = await new Promise(ok => {
    const q = http.get({ host: '127.0.0.1', port: srv.port, path: '/api/core/events', headers: { Host: `127.0.0.1:${srv.port}` } }, res => {
      res.setEncoding('utf8').on('data', d => { for (const l of d.split('\n')) if (l.startsWith('data: ')) { const ev = JSON.parse(l.slice(6)); seen.push(ev); if (ev.type === 'core:ready') ok(q); } });
    });
  });
  await api('POST', '/emit', {});
  for (let i = 0; i < 50 && !seen.some(e => e.type === 'demo-proc:ping'); i++) await new Promise(r => setTimeout(r, 50));
  req.destroy();
  assert.deepEqual(seen.find(e => e.type === 'demo-proc:ping')?.data, { n: 1 }, JSON.stringify(seen.map(e => e.type)));

  const s = await api('GET', '/events');
  assert.match(s.headers['content-type'], /text\/event-stream/);
  assert.deepEqual(s.events.map(e => e.data), [{ i: 0 }, { i: 1 }, { i: 2 }]);
  assert.match(s.text, /id: e2\n/);
  // lo stream resta aperto dopo il ritorno del gestore, come ctx.sse(res) di Kelbo 2
  const later = await api('GET', '/events?later=1');
  assert.deepEqual(later.events.map(e => [e.type, e.data]), [['now', 0], ['later', 1], ['later', 2]]);

  const f = await api('GET', '/file');
  assert.equal(f.status, 200);
  assert.match(f.headers['content-disposition'], /demo\.txt/);
  assert.equal(f.text, 'riga 0\nriga 1\nriga 2\n');
  const broken = await new Promise(resolve => {
    http.get({ host: '127.0.0.1', port: srv.port, path: '/api/ext/demo-proc/file?broken=1', headers: { Host: `127.0.0.1:${srv.port}` } }, res => {
      res.on('data', () => {});
      res.on('end', () => resolve('complete'));
      res.on('error', () => resolve('aborted'));
      res.on('aborted', () => resolve('aborted'));
    }).on('error', () => resolve('aborted'));
  });
  assert.equal(broken, 'aborted');
});

test('strumento MCP e servizio per un\'estensione JavaScript', async () => {
  const client = await mcpClient(srv);
  try {
    const r = await client.callTool({ name: 'demo_proc_twice', arguments: { n: 21 } });
    assert.deepEqual(r.structuredContent, { value: 42 });
  } finally {
    await client.close();
  }
  const r = await srv.request('GET', '/api/ext/demo-user/twice/8');
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json, { v: 16 });
});

test('crash: le rotte rispondono 502, poi il processo riparte', async () => {
  const before = (await api('GET', '/info')).json.pid;
  await api('POST', '/crash', {}).catch(() => {});
  let r, again;
  for (let i = 0; i < 100; i++) {
    r = await api('GET', '/info');
    if (r.status === 200 && r.json.pid !== before) { again = r.json.pid; break; }
    assert.ok([200, 502].includes(r.status), r.text);
    await new Promise(res => setTimeout(res, 100));
  }
  assert.ok(again, 'riavviato');
  assert.deepEqual((await api('GET', '/items')).json, ['a', 'b']);
});

test('disattivata e riattivata: il processo si ferma e riparte', async () => {
  const pid = (await api('GET', '/info')).json.pid;
  let r = await srv.request('POST', '/api/core/extensions-admin/demo-proc/enabled', { body: { enabled: false } });
  assert.equal(r.status, 200, r.text);
  const alive = p => { try { process.kill(p, 0); return true; } catch { return false; } };
  for (let i = 0; i < 50 && alive(pid); i++) await new Promise(res => setTimeout(res, 100));
  assert.equal(alive(pid), false, 'processo fermato');
  r = await srv.request('POST', '/api/core/extensions-admin/demo-proc/enabled', { body: { enabled: true } });
  assert.equal(r.status, 200, r.text);
  r = await api('GET', '/info');
  assert.equal(r.status, 200, r.text);
  assert.notEqual(r.json.pid, pid);
});

test('installata da un tag: l\'eseguibile scaricato dalla release e avviato', async () => {
  const target = (await srv.request('GET', '/api/core/update')).json.install.target;
  const asset = `kelbo-demo-${target}${target.includes('windows') ? '.exe' : ''}`;
  const bytes = fs.readFileSync(built);
  const sha = require('crypto').createHash('sha256').update(bytes).digest('hex');
  const assets = http.createServer((req, res) => {
    const [, tag, file] = decodeURIComponent(req.url).split('/');
    if (tag !== 'demo-proc@1.0.0') { res.writeHead(404); res.end(); return; }
    if (file === 'SHA256SUMS') res.end(`${sha}  ${asset}\n`);
    else if (file === asset) res.end(bytes);
    else { res.writeHead(404); res.end(); }
  });
  await new Promise(r => assets.listen(0, '127.0.0.1', r));
  // il repository: la cartella dell'estensione senza bin/
  const repo = tmpDir('kelbo-proc-repo-');
  git(repo, 'init', '-q', '-b', 'main');
  fs.cpSync(demoDir, path.join(repo, 'demo-proc'), { recursive: true });
  fs.rmSync(path.join(repo, 'demo-proc', 'bin'), { recursive: true });
  git(repo, 'add', '-A'); git(repo, 'commit', '-qm', 'demo'); git(repo, 'tag', 'demo-proc@1.0.0');
  const other = await startServer({ projects: [] }, { env: { KELBO_EXT_ASSETS_URL: `http://127.0.0.1:${assets.address().port}` } });
  try {
    const p = await other.request('POST', '/api/core/extensions-admin/preview', { body: { source: repo, folder: 'demo-proc' } });
    assert.equal(p.status, 200, p.text);
    const ev = (await other.request('POST', '/api/core/extensions-admin/install', { body: { id: p.json.id } })).events;
    assert.ok(ev.find(e => e.type === 'done'), JSON.stringify(ev.at(-1)));
    const r = await other.request('GET', '/api/ext/demo-proc/info');
    assert.equal(r.status, 200, r.text);
    assert.equal(r.json.code, 'demo-proc');
  } finally {
    await other.stop(); assets.close();
  }
});
