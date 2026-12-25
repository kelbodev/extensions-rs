// Language server dei provider: avvio al primo file, testo allineato, richieste ammesse con i
// percorsi del progetto, problemi in SSE, non disponibile, riavvio dopo un'uscita.
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const http = require('http');
const kit = require('../../testkit');
// in Rust (3.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('editor', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, writeExtension } = kit;

const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));
const FAKE = path.join(__dirname, 'fixtures', 'fake-lsp.js');
let srv, dir, other, exts;
const api = (m, p, body) => srv.request(m, `/api/ext/editor${p}`, body !== undefined ? { body } : {});
const post = (p, body) => api('POST', `/projects/app/lsp/${p}`, body);
const KEY = 'app|fake-lsp/fake';

// eventi SSE del progetto finché non arriva quello cercato
function waitEvent(project, match, timeout = 10000) {
  return new Promise((ok, fail) => {
    const req = http.get({ host: '127.0.0.1', port: srv.port, path: `/api/ext/editor/projects/${project}/lsp/events`, headers: { Accept: 'text/event-stream', Host: `127.0.0.1:${srv.port}` } }, res => {
      let buf = '';
      res.setEncoding('utf8').on('data', d => {
        buf += d;
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const chunk = buf.slice(0, i); buf = buf.slice(i + 2);
          const line = chunk.split('\n').find(l => l.startsWith('data: '));
          if (!line) continue;
          const ev = JSON.parse(line.slice(6));
          if (match(ev)) { clearTimeout(timer); req.destroy(); ok(ev); return; }
        }
      });
    });
    req.on('error', () => {});
    const timer = setTimeout(() => { req.destroy(); fail(new Error('no event')); }, timeout);
  });
}

before(async () => {
  dir = tmpDir('kelbo-lsp-');
  other = tmpDir('kelbo-lsp-other-');
  fs.mkdirSync(path.join(dir, 'src'));
  fs.writeFileSync(path.join(dir, 'src', 'main.ts'), 'const total = sum(1, 2);\n');
  fs.writeFileSync(path.join(dir, 'src', 'def.ts'), '// sum\nexport const sum = (a: number, b: number) => a + b;\n');
  fs.writeFileSync(path.join(dir, 'README.md'), '# x\n');
  fs.writeFileSync(path.join(other, 'nolsp'), '');
  fs.writeFileSync(path.join(other, 'a.ts'), 'x\n');
  exts = tmpDir('kelbo-lsp-ext-');
  writeExtension(exts, 'fake-lsp', {
    'setting.json': {
      name: 'Fake LSP', code: 'fake-lsp', version: '1.0.0', kelbo: '^2.31', color: '#336699', icon: 'code',
      provides: [{ capability: 'language-server', id: 'fake', title: { it: 'Finto', en: 'Fake' }, handler: 'fake' }],
      backend: { module: 'server.js' },
    },
    'i18n/it.json': { 'errors.no_compiler': 'Manca il compilatore in {dir}' },
    'i18n/en.json': { 'errors.no_compiler': 'No compiler in {dir}' },
    'server.js': `const fs = require('fs'), path = require('path');
module.exports = ctx => ({ providers: { fake: {
  extensions: ['.ts'],
  languageId: file => 'typescript',
  start({ root }) {
    if (fs.existsSync(path.join(root, 'nolsp'))) return { unavailable: ctx.error(404, 'no_compiler', { dir: 'x' }) };
    return { command: process.execPath, args: [${JSON.stringify(FAKE)}], env: fs.existsSync(path.join(root, 'crash')) ? { FAKE_LSP_CRASH: '1' } : {}, settings: { fake: { option: 'on' } } };
  },
} } });`,
  });
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: dir }, { id: 'other', label: 'Other', path: other }] }, { install: [EXT, path.join(exts, 'fake-lsp')] });
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-lsp' } });
});
after(async () => { await srv?.stop(); for (const d of [dir, other, exts]) fs.rmSync(d, { recursive: true, force: true }); });

test('file con un language server: lettura, apertura, problemi e testo non salvato', async () => {
  assert.equal((await api('GET', '/projects/app/file?path=src%2Fmain.ts')).json.languageServer, true);
  assert.equal((await api('GET', '/projects/app/file?path=README.md')).json.languageServer, false);
  let r = await post('open', { path: 'README.md', content: '# x\n' });
  assert.deepEqual(r.json, { servers: [], diagnostics: [] });
  r = await post('open', { path: 'src/main.ts', content: 'const total = sum(1, 2);\nbad\n', locale: 'it' });
  assert.equal(r.status, 200, r.text);
  const [s] = r.json.servers;
  assert.equal(s.key, KEY);
  assert.equal(s.state, 'ready');
  assert.deepEqual(s.title, { it: 'Finto', en: 'Fake' });
  assert.deepEqual(s.capabilities.completion, { triggerCharacters: ['.'], resolve: true });
  assert.equal(s.capabilities.prepareRename, true);
  // i problemi arrivano in SSE, e al prossimo open sono già nella risposta
  const ev = waitEvent('app', e => e.type === 'diagnostics' && e.data.path === 'src/main.ts' && e.data.diagnostics.length === 0);
  await new Promise(x => setTimeout(x, 200));
  r = await post('open', { path: 'src/main.ts', content: 'const total = sum(1, 2);\nbad\n' });
  assert.equal(r.json.diagnostics[0].diagnostics[0].message, 'bad thing (it)');
  assert.deepEqual(r.json.diagnostics[0].diagnostics[0].range.start, { line: 1, character: 0 });
  r = await post('change', { path: 'src/main.ts', content: 'const total = sum(1, 2);\n' });
  assert.deepEqual(r.json, { sent: 1 });
  assert.equal((await ev).data.server, KEY);
  assert.equal(fs.readFileSync(path.join(dir, 'src', 'main.ts'), 'utf8'), 'const total = sum(1, 2);\n'); // niente scritto
});

test('richieste: completamento, dettagli, hover, firma, definizione, riferimenti, rinomina', async () => {
  const req = (method, params) => post('request', { server: KEY, path: 'src/main.ts', method, params });
  let r = await req('textDocument/completion', { position: { line: 0, character: 14 }, context: { triggerKind: 1 } });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.result.items.map(i => i.label), ['fakeOne', 'fakeTwo', 'settingIs']);
  assert.equal(r.json.result.items[2].detail, 'on'); // workspace/configuration dalle impostazioni del provider
  r = await req('completionItem/resolve', r.json.result.items[0]);
  assert.equal(r.json.result.documentation.value, 'Docs of **fakeOne**');
  r = await req('textDocument/hover', { position: { line: 0, character: 8 } });
  assert.match(r.json.result.contents.value, /Hover of \*total\*/);
  r = await req('textDocument/signatureHelp', { position: { line: 0, character: 18 }, context: { triggerKind: 2, triggerCharacter: ',', isRetrigger: true } });
  assert.equal(r.json.result.activeParameter, 1);
  r = await req('textDocument/definition', { position: { line: 0, character: 15 } });
  assert.deepEqual(r.json.result, [{ path: 'src/def.ts', range: { start: { line: 1, character: 13 }, end: { line: 1, character: 18 } } }]);
  r = await req('textDocument/references', { position: { line: 0, character: 15 } });
  assert.deepEqual(r.json.result.map(x => [x.path || 'OUT', x.text ?? null]), [['src/def.ts', 'export const sum = (a: number, b: number) => a + b;'], ['src/main.ts', 'const total = sum(1, 2);'], ['OUT', null]]);
  assert.equal(r.json.result[2].outside, path.resolve('/elsewhere/lib.d.ts'));
  r = await req('textDocument/prepareRename', { position: { line: 0, character: 8 } });
  assert.equal(r.json.result.placeholder, 'total');
  r = await req('textDocument/rename', { position: { line: 0, character: 8 }, newName: 'grand' });
  assert.deepEqual(r.json.result.changes, [{ path: 'src/main.ts', edits: [{ range: { start: { line: 0, character: 6 }, end: { line: 0, character: 11 } }, newText: 'grand' }] }]);
  // solo i metodi ammessi, parametri controllati, file del progetto
  assert.equal((await req('workspace/executeCommand', {})).status, 400);
  assert.equal((await req('textDocument/hover', { position: { line: -1, character: 0 } })).status, 400);
  assert.equal((await req('textDocument/rename', { position: { line: 0, character: 0 }, newName: '' })).status, 400);
  assert.equal((await post('request', { server: KEY, path: '../x.ts', method: 'textDocument/hover', params: { position: { line: 0, character: 0 } } })).status, 400);
  assert.equal((await post('request', { server: 'other|fake-lsp/fake', path: 'src/main.ts', method: 'textDocument/hover', params: { position: { line: 0, character: 0 } } })).status, 409);
  assert.equal((await post('close', { path: 'src/main.ts' })).status, 200);
  assert.equal((await post('close', { path: '../x' })).status, 400);
});

test('provider non disponibile nel progetto: il motivo, nessun processo', async () => {
  const r = await api('POST', '/projects/other/lsp/open', { path: 'a.ts', content: 'x\n' });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.servers, [{ key: 'other|fake-lsp/fake', title: { it: 'Finto', en: 'Fake' }, state: 'unavailable', error: { error: 'Manca il compilatore in x', code: 'fake-lsp.no_compiler', params: { dir: 'x' } } }]);
});

test('server che esce: stato in SSE, riavvio al file successivo', async () => {
  fs.writeFileSync(path.join(dir, 'crash'), '');
  await post('restart', { server: KEY });
  let r = await post('open', { path: 'src/main.ts', content: 'x\n' });
  assert.equal(r.json.servers[0].state, 'ready');
  const ev = waitEvent('app', e => e.type === 'state' && e.data.state === 'error');
  r = await post('request', { server: KEY, path: 'src/main.ts', method: 'textDocument/hover', params: { position: { line: 0, character: 0 } } });
  assert.equal(r.status, 502);
  assert.match((await ev).data.error.error, /exit 3/);
  fs.rmSync(path.join(dir, 'crash'));
  r = await post('open', { path: 'src/main.ts', content: 'x\n' });
  assert.equal(r.json.servers[0].state, 'ready');
  assert.equal((await post('restart', { server: 'other|x' })).status, 400);
});

test('master password bloccata: niente language server', async () => {
  await srv.request('POST', '/api/core/vault/lock', { body: {} });
  try {
    assert.equal((await post('open', { path: 'src/main.ts', content: 'x' })).status, 423);
    assert.equal((await api('GET', '/projects/app/lsp/events')).status, 423);
  } finally {
    await srv.request('POST', '/api/core/vault/unlock', { body: { password: 'master-password-lsp' } });
  }
});
