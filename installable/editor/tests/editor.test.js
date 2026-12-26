// Editor: cartelle e file di un progetto, lettura e salvataggio; percorsi sempre dentro la cartella
// del progetto (anche con i link), file binari e troppo grandi, conflitto se il file è cambiato
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { pathToFileURL } = require('url');
const { execFileSync } = require('child_process');
const kit = require('../../testkit');
// in Rust (3.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('editor', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, i18nProblems } = kit;

const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));
const WIN = process.platform === 'win32';
let srv, dir, outside, repo;
const g = (...args) => execFileSync('git', args, { cwd: repo, stdio: 'pipe' });
const api = (m, p, body) => srv.request(m, `/api/ext/editor${p}`, body !== undefined ? { body } : {});
const tree = p => api('GET', `/projects/app/tree?path=${encodeURIComponent(p)}`);
const read = p => api('GET', `/projects/app/file?path=${encodeURIComponent(p)}`);

before(async () => {
  dir = tmpDir('kelbo-editor-');
  outside = tmpDir('kelbo-editor-out-');
  fs.mkdirSync(path.join(dir, 'src', 'lib'), { recursive: true });
  fs.mkdirSync(path.join(dir, '.git'));
  fs.writeFileSync(path.join(dir, 'src', 'app.ts'), 'const a: number = 1;\n');
  fs.writeFileSync(path.join(dir, 'src', 'lib', 'b.js'), 'export default 2;\n');
  fs.writeFileSync(path.join(dir, 'README.md'), '# app\n');
  fs.writeFileSync(path.join(dir, 'logo.png'), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0, 0, 0, 0]));
  fs.writeFileSync(path.join(dir, 'big.log'), 'x'.repeat(2 * 1024 * 1024 + 1));
  fs.writeFileSync(path.join(outside, 'secret.txt'), 'segreto\n');
  if (!WIN) fs.symlinkSync(path.join(outside, 'secret.txt'), path.join(dir, 'link-out.txt'));
  // repository git: un file modificato, uno nuovo, uno eliminato, uno ignorato; "web" è un progetto
  // in una sua sottocartella
  repo = tmpDir('kelbo-editor-git-');
  g('init', '-q', '-b', 'main');
  g('config', 'user.email', 'test@example.invalid'); g('config', 'user.name', 'Test');
  fs.mkdirSync(path.join(repo, 'web', 'src'), { recursive: true });
  fs.writeFileSync(path.join(repo, 'web', 'src', 'a.js'), 'uno\ndue\ntre\n');
  fs.writeFileSync(path.join(repo, 'web', 'src', 'gone.js'), 'x\n');
  fs.writeFileSync(path.join(repo, 'root.txt'), 'r\n');
  fs.writeFileSync(path.join(repo, '.gitignore'), 'dist/\n');
  g('add', '.'); g('commit', '-q', '-m', 'primo');
  fs.writeFileSync(path.join(repo, 'web', 'src', 'a.js'), 'uno\nDUE\ntre\n');
  fs.writeFileSync(path.join(repo, 'web', 'src', 'new.js'), 'n\n');
  fs.rmSync(path.join(repo, 'web', 'src', 'gone.js'));
  fs.mkdirSync(path.join(repo, 'web', 'dist'));
  fs.writeFileSync(path.join(repo, 'web', 'dist', 'out.js'), 'o\n');
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: dir }, { id: 'web', label: 'Web', path: path.join(repo, 'web') }] }, { install: [EXT] });
  // senza master password: tutto 423 (vault da creare)
  const r = await tree('');
  assert.equal(r.status, 423);
  assert.equal(r.json.code, 'core.vault_missing');
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-ed' } });
});
after(async () => { await srv?.stop(); for (const d of [dir, outside, repo]) fs.rmSync(d, { recursive: true, force: true }); });

test('traduzioni', () => assert.deepEqual(i18nProblems(EXT), []));

test('cartelle: prima le cartelle, .git nascosta, una cartella alla volta', async () => {
  let r = await tree('');
  assert.equal(r.status, 200, r.text);
  const names = r.json.entries.map(e => `${e.type}:${e.name}`);
  assert.deepEqual(names.slice(0, 1), ['dir:src']);
  assert.ok(names.includes('file:README.md'));
  assert.ok(!names.some(n => n.endsWith(':.git')));
  r = await tree('src');
  assert.deepEqual(r.json.entries.map(e => e.name), ['lib', 'app.ts']);
  assert.equal((await tree('src/app.ts')).status, 400);
  assert.equal((await tree('nope')).status, 404);
  assert.equal((await api('GET', '/projects/altro/tree?path=')).status, 404);
});

test('percorsi fuori dal progetto rifiutati', async () => {
  for (const p of ['../x', 'src/../../x', '/etc/passwd', 'src/./app.ts', '..']) {
    const r = await read(p);
    assert.equal(r.status, 400, `${p}: ${r.text}`);
  }
  if (!WIN) {
    const r = await read('link-out.txt');
    assert.equal(r.status, 400);
    assert.equal(r.json.code, 'editor.outside');
    const w = await api('PUT', '/projects/app/file', { path: 'link-out.txt', content: 'x' });
    assert.equal(w.status, 400);
    assert.equal(fs.readFileSync(path.join(outside, 'secret.txt'), 'utf8'), 'segreto\n');
  }
});

test('lettura: testo, binario, troppo grande', async () => {
  let r = await read('src/app.ts');
  assert.equal(r.status, 200);
  assert.equal(r.json.content, 'const a: number = 1;\n');
  assert.equal(r.json.writable, true);
  assert.equal(typeof r.json.mtime, 'number');
  r = await read('logo.png');
  assert.equal(r.json.binary, true);
  assert.equal(r.json.content, undefined);
  r = await read('big.log');
  assert.equal(r.json.tooLarge, true);
  assert.equal(r.json.content, undefined);
});

test('salvataggio: sul posto, conflitto se cambiato sul disco, solo file esistenti', async () => {
  const file = path.join(dir, 'README.md');
  const first = (await read('README.md')).json;
  let r = await api('PUT', '/projects/app/file', { path: 'README.md', content: '# app\n\nnuovo\n', mtime: first.mtime });
  assert.equal(r.status, 200, r.text);
  assert.equal(fs.readFileSync(file, 'utf8'), '# app\n\nnuovo\n');
  // cambiato da un altro programma: 409 con l'mtime nuovo, poi force sovrascrive
  const later = new Date(Date.now() + 5000);
  fs.writeFileSync(file, 'da fuori\n');
  fs.utimesSync(file, later, later);
  r = await api('PUT', '/projects/app/file', { path: 'README.md', content: 'mio\n', mtime: r.json.mtime });
  assert.equal(r.status, 409);
  assert.equal(r.json.code, 'editor.changed_on_disk');
  assert.equal(fs.readFileSync(file, 'utf8'), 'da fuori\n');
  r = await api('PUT', '/projects/app/file', { path: 'README.md', content: 'mio\n', mtime: 1, force: true });
  assert.equal(r.status, 200);
  assert.equal(fs.readFileSync(file, 'utf8'), 'mio\n');
  assert.equal((await api('PUT', '/projects/app/file', { path: 'nuovo.txt', content: 'x' })).status, 404);
  assert.ok(!fs.existsSync(path.join(dir, 'nuovo.txt')));
  assert.equal((await api('PUT', '/projects/app/file', { path: 'src', content: 'x' })).status, 400);
  assert.equal((await api('PUT', '/projects/app/file', { path: 'README.md', content: 5 })).status, 400);
});

test('master password bloccata: niente cartelle, file né git; CodeMirror sì', async () => {
  const l = await srv.request('POST', '/api/core/vault/lock', { body: {} });
  assert.equal(l.json?.state, 'locked', l.text);
  try {
    for (const r of [await tree(''), await read('README.md'), await api('PUT', '/projects/app/file', { path: 'README.md', content: 'x' }), await api('GET', '/projects/app/git'), await api('POST', '/projects/app/entries', { path: 'x.txt', type: 'file' }), await api('POST', '/projects/app/rename', { from: 'README.md', to: 'R.md' }), await api('DELETE', '/projects/app/entries?path=README.md'), await api('GET', '/projects/app/files'), await api('POST', '/projects/app/search', { q: 'x' }), await api('POST', '/locate', { path: 'README.md' }), await api('POST', '/projects/app/format', { path: 'README.md', content: 'x' })]) {
      assert.equal(r.status, 423);
      assert.equal(r.json.code, 'core.vault_locked');
    }
    assert.equal((await api('GET', '/vendor/codemirror.js')).status, 200);
  } finally {
    const u = await srv.request('POST', '/api/core/vault/unlock', { body: { password: 'master-password-ed' } });
    assert.equal(u.status, 200, u.text);
  }
  assert.equal((await tree('')).status, 200);
});

test('git: stato dei file nel progetto (sottocartella del repository)', async () => {
  let r = await api('GET', '/projects/web/git');
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.repo, true);
  assert.equal(r.json.branch, 'main');
  assert.deepEqual(r.json.files, { 'src/a.js': 'modified', 'src/gone.js': 'deleted', 'src/new.js': 'untracked', 'dist/': 'ignored' });
  // non è un repository
  r = await api('GET', '/projects/app/git');
  assert.deepEqual(r.json, { repo: false });
});

test('nuovi file e cartelle, rinomina, eliminazione', async () => {
  const at = (...p) => path.join(dir, ...p);
  let r = await api('POST', '/projects/app/entries', { path: 'src/nuova', type: 'dir' });
  assert.equal(r.status, 200, r.text);
  assert.ok(fs.statSync(at('src', 'nuova')).isDirectory());
  r = await api('POST', '/projects/app/entries', { path: 'src/nuova/x.ts', type: 'file' });
  assert.deepEqual(r.json, { path: 'src/nuova/x.ts', type: 'file' });
  assert.equal(fs.readFileSync(at('src', 'nuova', 'x.ts'), 'utf8'), '');
  // già esistente, cartella che non c'è, nomi non validi, fuori dal progetto, .git
  assert.equal((await api('POST', '/projects/app/entries', { path: 'src/app.ts', type: 'file' })).status, 409);
  // cartelle intermedie create; con un nome non valido nessuna
  r = await api('POST', '/projects/app/entries', { path: 'manca/sotto/x.ts', type: 'file' });
  assert.equal(r.status, 200, r.text);
  assert.ok(fs.statSync(at('manca', 'sotto', 'x.ts')).isFile());
  fs.rmSync(at('manca'), { recursive: true });
  assert.equal((await api('POST', '/projects/app/entries', { path: 'nuova/../x.ts', type: 'file' })).status, 400);
  assert.equal((await api('POST', '/projects/app/entries', { path: 'src/app.ts/x.ts', type: 'file' })).status, 400);
  assert.ok(!fs.existsSync(at('nuova')));
  for (const p of ['src/..', '../fuori.txt', '/tmp/x', '.git/hooks/pre-commit', '.git', '', 'src/a\u0001b']) {
    const res = await api('POST', '/projects/app/entries', { path: p, type: 'file' });
    assert.equal(res.status, 400, `${JSON.stringify(p)}: ${res.text}`);
  }
  assert.equal((await api('POST', '/projects/app/entries', { path: 'y', type: 'link' })).status, 400);
  // rinomina e sposta, mai sopra una voce che c'è né dentro se stessa
  r = await api('POST', '/projects/app/rename', { from: 'src/nuova/x.ts', to: 'src/nuova/y.ts' });
  assert.deepEqual(r.json, { from: 'src/nuova/x.ts', to: 'src/nuova/y.ts' });
  assert.ok(fs.existsSync(at('src', 'nuova', 'y.ts')) && !fs.existsSync(at('src', 'nuova', 'x.ts')));
  assert.equal((await api('POST', '/projects/app/rename', { from: 'src/nuova/y.ts', to: 'src/app.ts' })).status, 409);
  assert.equal((await api('POST', '/projects/app/rename', { from: 'src/nuova', to: 'src/nuova/dentro' })).status, 400);
  assert.equal((await api('POST', '/projects/app/rename', { from: 'src/nuova/y.ts', to: '../y.ts' })).status, 400);
  r = await api('POST', '/projects/app/rename', { from: 'src/nuova', to: 'altra' });
  assert.equal(r.status, 200, r.text);
  assert.ok(fs.existsSync(at('altra', 'y.ts')));
  // eliminazione: file, cartella con quello che contiene
  assert.equal((await api('DELETE', '/projects/app/entries?path=altra%2Fy.ts')).status, 200);
  assert.ok(!fs.existsSync(at('altra', 'y.ts')));
  fs.writeFileSync(at('altra', 'z.txt'), 'z');
  assert.equal((await api('DELETE', '/projects/app/entries?path=altra')).status, 200);
  assert.ok(!fs.existsSync(at('altra')));
  assert.equal((await api('DELETE', '/projects/app/entries?path=altra')).status, 404);
  assert.equal((await api('DELETE', '/projects/app/entries?path=')).status, 400);
  assert.equal((await api('DELETE', '/projects/app/entries?path=.git')).status, 400);
  assert.ok(fs.existsSync(at('.git')));
  assert.equal((await read('.git/config')).status, 400);
  if (!WIN) {
    // un link verso fuori: si elimina il link, non il file a cui punta
    fs.symlinkSync(path.join(outside, 'secret.txt'), at('link2.txt'));
    assert.equal((await api('DELETE', '/projects/app/entries?path=link2.txt')).status, 200);
    assert.ok(!fs.existsSync(at('link2.txt')));
    assert.equal(fs.readFileSync(path.join(outside, 'secret.txt'), 'utf8'), 'segreto\n');
    // né creare né rinominare passando da una cartella che è un link verso fuori
    fs.symlinkSync(outside, at('fuori'));
    assert.equal((await api('POST', '/projects/app/entries', { path: 'fuori/nuovo.txt', type: 'file' })).status, 400);
    assert.equal((await api('POST', '/projects/app/entries', { path: 'fuori/a/b.txt', type: 'file' })).status, 400);
    assert.ok(!fs.existsSync(path.join(outside, 'a')));
    assert.equal((await api('POST', '/projects/app/rename', { from: 'README.md', to: 'fuori/R.md' })).status, 400);
    assert.ok(!fs.existsSync(path.join(outside, 'nuovo.txt')));
    fs.unlinkSync(at('fuori'));
  }
});

test('elenco dei file: git (tracciati e nuovi, non gli ignorati) o cartella senza dipendenze', async () => {
  let r = await api('GET', '/projects/web/files');
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.files, ['src/a.js', 'src/new.js']);
  fs.mkdirSync(path.join(dir, 'node_modules', 'x'), { recursive: true });
  fs.writeFileSync(path.join(dir, 'node_modules', 'x', 'i.js'), '');
  r = await api('GET', '/projects/app/files');
  assert.ok(r.json.files.includes('src/app.ts') && r.json.files.includes('README.md'));
  assert.ok(!r.json.files.some(f => f.startsWith('node_modules/') || f.startsWith('.git/')));
  fs.rmSync(path.join(dir, 'node_modules'), { recursive: true });
});

test('cerca nel progetto: testo, parola intera, espressione regolare, maiuscole', async () => {
  fs.writeFileSync(path.join(dir, 'src', 'find.ts'), 'const total = 1;\nconst subtotal = total + 2;\nTOTAL\n');
  const search = body => api('POST', '/projects/app/search', body);
  let r = await search({ q: 'total' });
  assert.equal(r.status, 200, r.text);
  const hits = r.json.results.filter(h => h.path === 'src/find.ts');
  assert.deepEqual(hits.map(h => [h.line, h.column, h.length]), [[1, 7, 5], [2, 10, 5], [2, 18, 5], [3, 1, 5]]);
  assert.equal(hits[0].text.slice(hits[0].offset, hits[0].offset + 5), 'total');
  r = await search({ q: 'total', word: true, matchCase: true });
  assert.deepEqual(r.json.results.filter(h => h.path === 'src/find.ts').map(h => h.line), [1, 2]);
  r = await search({ q: 'sub\\w+', regex: true });
  assert.deepEqual(r.json.results.map(h => h.path), ['src/find.ts']);
  r = await search({ q: 'a.b' }); // testo, non espressione: il punto è un punto
  assert.equal(r.json.results.length, 0);
  assert.equal((await search({ q: '(' , regex: true })).status, 400);
  assert.equal((await search({ q: '' })).status, 400);
  fs.rmSync(path.join(dir, 'src', 'find.ts'));
});

test('percorsi delle uscite: relativi al progetto dell\'uscita, assoluti, con un link', async () => {
  const loc = body => api('POST', '/locate', body);
  let r = await loc({ path: 'src/app.ts', project: 'app' });
  assert.deepEqual(r.json, { project: 'app', path: 'src/app.ts' });
  r = await loc({ path: 'src/a.js' }); // trovato nel progetto che ce l'ha
  assert.deepEqual(r.json, { project: 'web', path: 'src/a.js' });
  r = await loc({ path: path.join(repo, 'web', 'src', 'a.js') });
  assert.deepEqual(r.json, { project: 'web', path: 'src/a.js' });
  assert.equal((await loc({ path: path.join(outside, 'secret.txt') })).status, 404);
  assert.equal((await loc({ path: '../x/secret.txt', project: 'app' })).status, 404);
  assert.equal((await loc({ path: 'nessuno.ts' })).status, 404);
  if (!WIN) assert.equal((await loc({ path: 'link-out.txt', project: 'app' })).status, 404);
});

test('formattazione con il Prettier del progetto', async () => {
  const at = (...p) => path.join(dir, ...p);
  let r = await read('src/app.ts');
  assert.equal(r.json.formatter, false);
  assert.equal((await api('POST', '/projects/app/format', { path: 'src/app.ts', content: 'x' })).status, 404);
  // un finto prettier: maiuscole, e errore per i file .bad
  fs.mkdirSync(at('node_modules', 'prettier', 'bin'), { recursive: true });
  fs.writeFileSync(at('node_modules', 'prettier', 'package.json'), JSON.stringify({ name: 'prettier', version: '9.9.9', bin: { prettier: 'bin/prettier.cjs' } }));
  fs.writeFileSync(at('node_modules', 'prettier', 'bin', 'prettier.cjs'), `let s = ''; process.stdin.on('data', d => s += d).on('end', () => {
    const file = process.argv[process.argv.indexOf('--stdin-filepath') + 1];
    if (file.endsWith('.bad')) { process.stderr.write('[error] No parser could be inferred'); process.exit(2); }
    process.stdout.write(s.toUpperCase());
  });`);
  fs.writeFileSync(at('x.bad'), 'x');
  try {
    r = await read('src/app.ts');
    assert.equal(r.json.formatter, true);
    r = await api('POST', '/projects/app/format', { path: 'src/app.ts', content: 'const a = 1;\n' });
    assert.equal(r.status, 200, r.text);
    assert.deepEqual(r.json, { content: 'CONST A = 1;\n', prettier: '9.9.9' });
    assert.equal(fs.readFileSync(at('src', 'app.ts'), 'utf8'), 'const a: number = 1;\n'); // non salva
    r = await api('POST', '/projects/app/format', { path: 'x.bad', content: 'x' });
    assert.equal(r.status, 422);
    assert.match(r.json.error, /No parser/);
  } finally {
    fs.rmSync(at('node_modules'), { recursive: true });
    fs.rmSync(at('x.bad'));
  }
});

test('il file com\'è nell\'ultimo commit, per le righe cambiate', async () => {
  let r = await api('GET', '/projects/web/head?path=src%2Fa.js');
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.tracked, true);
  assert.equal(typeof r.json.content, 'string');
  r = await api('GET', '/projects/web/head?path=src%2Fnew.js'); // non ancora nel commit
  assert.deepEqual(r.json, { tracked: false });
  r = await api('GET', '/projects/app/head?path=README.md'); // senza git
  assert.deepEqual(r.json, { tracked: false });
  assert.equal((await api('GET', '/projects/web/head?path=..%2Fx')).status, 400);
  r = await api('GET', '/projects/web/git');
  assert.match(r.json.head, /^[0-9a-f]{40}$/);
});

test('CodeMirror servito dal backend, con i linguaggi dell\'editor', async () => {
  const r = await api('GET', '/vendor/codemirror.js');
  assert.equal(r.status, 200);
  assert.match(r.headers['content-type'], /javascript/);
  assert.match(r.text, /^\/\*! CodeMirror 6 \(MIT/);
  const cm = await import(`data:text/javascript;base64,${Buffer.from(r.text).toString('base64')}`);
  for (const lang of ['typescript', 'html', 'scss', 'php', 'json', 'yaml', 'bash']) assert.equal(typeof cm.languages[lang], 'function', lang);
  const state = cm.EditorState.create({ doc: 'const a = 1;', extensions: [cm.languages.typescript()] });
  assert.equal(state.doc.lines, 1);
});

test('ESLint del progetto: problemi sul testo dell\'editor', async () => {
  const at = (...p) => path.join(dir, ...p);
  let r = await read('src/app.ts');
  assert.equal(r.json.linter, false);
  assert.equal((await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: 'x' })).status, 404);
  // un finto eslint: un problema per ogni "var", errore di configurazione per i file con "boom"
  fs.mkdirSync(at('node_modules', 'eslint', 'bin'), { recursive: true });
  fs.writeFileSync(at('node_modules', 'eslint', 'package.json'), JSON.stringify({ name: 'eslint', version: '9.1.0', bin: { eslint: './bin/eslint.js' } }));
  fs.writeFileSync(at('node_modules', 'eslint', 'bin', 'eslint.js'), `let s = ''; process.stdin.on('data', d => s += d).on('end', () => {
    const file = process.argv[process.argv.indexOf('--stdin-filename') + 1];
    if (s.includes('boom')) { process.stderr.write('Oops! Something went wrong: no config'); process.exit(2); }
    if (!process.argv.includes('--stdin') || !process.argv.includes('json')) process.exit(3);
    const messages = [];
    let off = 0;
    s.split('\\n').forEach((l, i) => { const c = l.indexOf('var '); if (c >= 0) messages.push({ ruleId: 'no-var', severity: 2, message: 'Unexpected var', line: i + 1, column: c + 1, endLine: i + 1, endColumn: c + 4, fix: { range: [off + c, off + c + 3], text: 'let' }, suggestions: [{ desc: 'Use const', fix: { range: [off + c, off + c + 3], text: 'const' } }] }); off += l.length + 1; });
    if (process.argv.includes('--fix-dry-run')) { process.stdout.write(JSON.stringify([{ filePath: file, messages: [], ...(s.includes('var ') ? { output: s.replace(/var /g, 'let ') } : {}) }])); process.exit(0); }
    if (s.includes('TODO')) messages.push({ ruleId: null, severity: 1, message: 'warn ' + process.cwd(), line: 1, column: 1 });
    process.stdout.write(JSON.stringify([{ filePath: file, messages }]));
    process.exit(messages.some(m => m.severity === 2) ? 1 : 0);
  });`);
  try {
    r = await read('src/app.ts');
    assert.equal(r.json.linter, true);
    assert.equal((await read('README.md')).json.linter, false); // non è un file da ESLint
    r = await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: 'let a;\n  var b = 1;\n' });
    assert.equal(r.status, 200, r.text);
    const fixAt = (line, character, text) => ({ range: { start: { line, character }, end: { line, character: character + 3 } }, newText: text });
    assert.deepEqual(r.json, { eslint: '9.1.0', diagnostics: [{ line: 2, column: 3, endLine: 2, endColumn: 6, severity: 'error', message: 'Unexpected var', rule: 'no-var', fix: fixAt(1, 2, 'let'), suggestions: [{ desc: 'Use const', fix: fixAt(1, 2, 'const') }] }] });
    // correzioni con i \r\n del file: righe e colonne dell'editor, senza i \r
    r = await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: 'let a;\r\nlet b;\r\n    var c = 1;\r\n' });
    assert.deepEqual(r.json.diagnostics[0].fix, fixAt(2, 4, 'let'));
    // tutte le correzioni insieme (--fix-dry-run): il testo corretto, il file non cambia
    r = await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: 'var a;\nvar b;\n', fixAll: true });
    assert.deepEqual(r.json, { output: 'let a;\nlet b;\n', eslint: '9.1.0' });
    r = await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: 'let a;\n', fixAll: true });
    assert.equal(r.json.output, null);
    r = await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: '// TODO\n' });
    assert.equal(r.json.diagnostics[0].severity, 'warning');
    assert.equal(r.json.diagnostics[0].message, `warn ${fs.realpathSync(dir)}`); // dalla cartella con node_modules
    r = await api('POST', '/projects/app/lint', { path: 'src/app.ts', content: 'boom' });
    assert.equal(r.status, 200);
    assert.deepEqual(r.json.diagnostics, []);
    assert.match(r.json.error, /no config/);
    assert.equal((await api('POST', '/projects/app/lint', { path: '../x.js', content: '' })).status, 400);
    assert.equal((await api('POST', '/projects/app/lint', { path: 'src/app.ts' })).status, 400);
    assert.equal(fs.readFileSync(at('src', 'app.ts'), 'utf8'), 'const a: number = 1;\n'); // non salva
  } finally {
    fs.rmSync(at('node_modules'), { recursive: true });
  }
});

test('apertura rapida, modifica minima, problemi nel documento, diff per righe', async () => {
  const m = await import(pathToFileURL(path.join(EXT, 'view.js')).href);
  const best = q => ['src/app/other/apple-composer.md', 'src/app/app.component.ts', 'README.md'].map(f => [f, m.fuzzyScore(q, f)]).filter(x => x[1]).sort((a, b) => b[1].score - a[1].score)[0]?.[0];
  assert.equal(best('appcomp'), 'src/app/app.component.ts');
  assert.equal(best('readme'), 'README.md');
  assert.equal(m.fuzzyScore('zzz', 'a.ts'), null);
  assert.deepEqual(m.minimalChange('const a=1\nb', 'const a = 1;\nb'), { from: 7, to: 9, insert: ' = 1;' });
  assert.deepEqual(m.minimalChange('x', 'x'), { from: 1, to: 1, insert: '' });
  const cm = await import(pathToFileURL(path.join(EXT, 'vendor', 'codemirror.min.js')).href);
  const doc = cm.EditorState.create({ doc: 'ab\n  var x\n' }).doc;
  assert.deepEqual(m.diagnosticRange(doc, { line: 2, column: 3, endLine: 2, endColumn: 6 }), [5, 8]);
  assert.deepEqual(m.diagnosticRange(doc, { line: 1, column: 1 }), [0, 1]); // senza fine: un carattere
  assert.deepEqual(m.diagnosticRange(doc, { line: 9, column: 99 }), [11, 11]); // oltre la fine
  assert.deepEqual(m.lineDiff(['a', 'b', 'c'], ['a', 'c']), [{ type: 'gone', start: 1, count: 0, oldStart: 1, oldCount: 1 }]);
  assert.deepEqual(m.lineDiff(['a'], ['a', 'n']), [{ type: 'add', start: 1, count: 1, oldStart: 1, oldCount: 0 }]);
  assert.deepEqual(m.lineDiff('a b c d e'.split(' '), 'a x c d f g'.split(' ')).map(h => [h.type, h.start, h.count]), [['mod', 1, 1], ['mod', 4, 2]]);
  assert.deepEqual(m.lineDiff(['x'], ['x']), []);
});

test('linguaggio dal nome del file e rientro del file', async () => {
  const { languageOf, indentUnit } = await import(pathToFileURL(path.join(EXT, 'view.js')).href);
  assert.equal(languageOf('src/app.component.ts'), 'typescript');
  assert.equal(languageOf('a/b/index.html'), 'html');
  assert.equal(languageOf('Dockerfile'), 'dockerfile');
  assert.equal(languageOf('Makefile'), null);
  assert.equal(languageOf('.env.local'), 'ini');
  assert.equal(languageOf('composer.json'), 'json');
  assert.equal(languageOf('LICENSE'), null);
  assert.equal(languageOf('archive.tar.gz'), null);
  // ogni linguaggio ha il suo modo in CodeMirror e un nome per la barra di stato
  const { LANG_NAMES } = await import(pathToFileURL(path.join(EXT, 'view.js')).href);
  const cm = await import(pathToFileURL(path.join(EXT, 'vendor', 'codemirror.min.js')).href);
  for (const lang of Object.keys(LANG_NAMES)) { assert.equal(typeof cm.languages[lang], 'function', lang); assert.ok(cm.languages[lang](), lang); }
  assert.equal(indentUnit('a\n    b\n        c\n'), '    ');
  assert.equal(indentUnit('a\n\tb\n\t\tc\n'), '\t');
  assert.equal(indentUnit('nessun rientro'), '  ');
});

test('sostituisci nel progetto: gruppi, esclusioni, a capo del file, percorsi fuori dal progetto', async () => {
  const at = (...p) => path.join(dir, ...p);
  fs.mkdirSync(at('rep'), { recursive: true });
  fs.writeFileSync(at('rep', 'a.js'), 'const userName = 1;\r\nlet userName2 = userName;\r\n');
  fs.writeFileSync(at('rep', 'b.js'), 'userName();\n');
  try {
    const q = { q: 'user(Name)', regex: true, matchCase: true, word: false };
    const found = await api('POST', '/projects/app/search', q);
    const hits = found.json.results.filter(h => h.path.startsWith('rep/'));
    assert.equal(hits.length, 4);
    // la seconda di a.js (riga 2, colonna 5) resta com'è
    const r = await api('POST', '/projects/app/replace', { ...q, replace: 'account$1', files: [{ path: 'rep/a.js', skip: [[2, 5]] }, { path: 'rep/b.js' }] });
    assert.equal(r.status, 200, r.text);
    assert.equal(r.json.replaced, 3);
    assert.deepEqual(r.json.files.map(f => [f.path, f.count]), [['rep/a.js', 2], ['rep/b.js', 1]]);
    assert.equal(fs.readFileSync(at('rep', 'a.js'), 'utf8'), 'const accountName = 1;\r\nlet userName2 = accountName;\r\n');
    assert.equal(fs.readFileSync(at('rep', 'b.js'), 'utf8'), 'accountName();\n');
    // fuori dal progetto: errore per quel file, gli altri vanno avanti
    const bad = await api('POST', '/projects/app/replace', { ...q, q: 'account', regex: false, replace: 'x', files: [{ path: '../fuori.js' }, { path: 'rep/b.js' }] });
    assert.equal(bad.status, 200);
    assert.equal(bad.json.errors[0].path, '../fuori.js');
    assert.equal(fs.readFileSync(at('rep', 'b.js'), 'utf8'), 'xName();\n');
    assert.equal((await api('POST', '/projects/app/replace', { ...q, replace: 'x', files: [] })).status, 400);
    assert.equal((await api('POST', '/projects/app/replace', { ...q, regex: true, q: '(', replace: 'x', files: [{ path: 'rep/b.js' }] })).status, 400);
  } finally { fs.rmSync(at('rep'), { recursive: true, force: true }); }
});

test('git blame: sul testo dell\'editor, nel progetto sottocartella del repository; dettagli del commit', async () => {
  let r = await api('POST', '/projects/web/blame', { path: 'src/a.js', content: 'uno\nDUE nuova\ntre\n' });
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.tracked, true);
  const [l1, l2, l3] = r.json.lines.map(i => r.json.commits[i]);
  assert.equal(l1.author, 'Test'); assert.equal(l1.summary, 'primo'); assert.equal(l1.sha, l3.sha);
  assert.ok(Number.isFinite(l1.time));
  assert.deepEqual(l2, { sha: '0'.repeat(40), uncommitted: true });
  r = await api('GET', `/projects/web/commit?sha=${l1.sha}`);
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.message, 'primo');
  assert.match(r.json.stat, /web\/src\/a\.js/);
  assert.equal((await api('GET', '/projects/web/commit?sha=--help')).status, 400);
  // file nuovo, o progetto senza repository: niente blame
  assert.equal((await api('POST', '/projects/web/blame', { path: 'src/new.js', content: 'n\n' })).json.tracked, false);
  assert.equal((await api('POST', '/projects/app/blame', { path: 'README.md', content: '# app\n' })).json.tracked, false);
  assert.equal((await api('POST', '/projects/web/blame', { path: '../root.txt', content: '' })).status, 400);
});

test('immagini per l\'anteprima Markdown: solo i tipi di immagine, dentro il progetto, senza script', async () => {
  fs.writeFileSync(path.join(dir, 'pic.svg'), '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>');
  let r = await srv.request('GET', '/api/ext/editor/projects/app/image?path=logo.png');
  assert.equal(r.status, 200);
  assert.equal(r.headers['content-type'], 'image/png');
  assert.equal(r.headers['x-content-type-options'], 'nosniff');
  r = await srv.request('GET', '/api/ext/editor/projects/app/image?path=pic.svg');
  assert.equal(r.headers['content-type'], 'image/svg+xml');
  assert.match(r.headers['content-security-policy'], /sandbox/);
  assert.equal((await srv.request('GET', '/api/ext/editor/projects/app/image?path=README.md')).status, 400);
  assert.equal((await srv.request('GET', '/api/ext/editor/projects/app/image?path=../x.png')).status, 400);
  if (!WIN) {
    fs.symlinkSync(path.join(outside, 'secret.txt'), path.join(dir, 'out.png'));
    assert.equal((await srv.request('GET', '/api/ext/editor/projects/app/image?path=out.png')).status, 400);
  }
});

test('stat dei file aperti: data di modifica, mancanti, fuori dal progetto', async () => {
  const r = await api('POST', '/projects/app/stat', { paths: ['README.md', 'nope.txt', '../x', 'src'] });
  assert.equal(r.status, 200, r.text);
  const [a, b, c, d] = r.json.files;
  assert.equal(a.path, 'README.md'); assert.ok(a.mtime > 0); assert.ok(a.size > 0);
  assert.deepEqual([b.missing, c.missing, d.missing], [true, true, true]);
  assert.equal((await api('POST', '/projects/app/stat', { paths: 'README.md' })).status, 400);
  assert.equal((await api('POST', '/projects/app/stat', { paths: Array(301).fill('a') })).status, 400);
});

// eventi SSE di /watch finché match(evento) restituisce true; ready() dopo il primo "ready"
function watchUntil(project, dirs, ready, match, timeout = 8000) {
  const http = require('http');
  return new Promise((ok, fail) => {
    const seen = [];
    const q = `/api/ext/editor/projects/${project}/watch?dirs=${encodeURIComponent(JSON.stringify(dirs))}`;
    const req = http.get({ host: '127.0.0.1', port: srv.port, path: q, headers: { Accept: 'text/event-stream', Host: `127.0.0.1:${srv.port}` } }, res => {
      if (res.statusCode !== 200) { res.resume(); req.destroy(); return ok({ status: res.statusCode, seen }); }
      let buf = '';
      res.setEncoding('utf8').on('data', d => {
        buf += d;
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const line = buf.slice(0, i).split('\n').find(l => l.startsWith('data: ')); buf = buf.slice(i + 2);
          if (!line) continue;
          const ev = JSON.parse(line.slice(6));
          seen.push(ev);
          if (ev.type === 'ready') ready(ev);
          else if (match(ev, seen)) { clearTimeout(timer); req.destroy(); ok({ status: 200, seen }); }
        }
      });
    });
    req.on('error', () => {});
    const timer = setTimeout(() => { req.destroy(); fail(new Error(`nessun evento: ${JSON.stringify(seen)}`)); }, timeout);
  });
}

test('sorveglianza dei file: nomi cambiati nelle cartelle chieste, cartelle con voci nuove, git', async () => {
  const has = (seen, p) => seen.some(e => e.type === 'changed' && e.data.paths.includes(p));
  // file cambiato e file nuovo in src/lib; .git della cartella non conta
  let r = await watchUntil('app', ['', 'src/lib'], ev => {
    assert.ok(ev.data.watching >= 2);
    fs.writeFileSync(path.join(dir, 'src', 'lib', 'b.js'), 'export default 3;\n');
    fs.writeFileSync(path.join(dir, 'src', 'lib', 'nuovo.js'), 'x\n');
  }, (_, seen) => has(seen, 'src/lib/b.js') && has(seen, 'src/lib/nuovo.js') && seen.some(e => e.type === 'changed' && e.data.dirs.includes('src/lib')));
  assert.equal(r.status, 200);
  fs.rmSync(path.join(dir, 'src', 'lib', 'nuovo.js'));
  // commit nel repository del progetto "web" (sottocartella): evento git
  r = await watchUntil('web', [''], () => {
    fs.writeFileSync(path.join(repo, 'web', 'w.txt'), 'w\n');
    g('add', '-A'); g('commit', '-q', '-m', 'watch');
  }, ev => ev.type === 'git');
  assert.equal(r.status, 200);
  // cartelle fuori dal progetto saltate, elenco non valido rifiutato
  r = await watchUntil('app', ['../', 'src'], ev => { assert.equal(ev.data.watching, 1); fs.writeFileSync(path.join(outside, 'secret.txt'), 'cambiato\n'); fs.writeFileSync(path.join(dir, 'src', 'app.ts'), 'const a: number = 2;\n'); },
    (_, seen) => has(seen, 'src/app.ts'));
  assert.ok(!r.seen.some(e => e.type === 'changed' && e.data.paths.some(p => p.includes('secret'))));
  assert.equal((await api('GET', `/projects/app/watch?dirs=${encodeURIComponent('{"a":1}')}`)).json.code, 'editor.bad_path');
});

test('sezione nativa: sidebar descritta, editor in un blocco web con view.js', async () => {
  const e = (await srv.request('GET', '/api/core/extensions')).json.find(x => x.code === 'editor');
  assert.equal(e.state, 'ok', JSON.stringify(e.error));
  assert.equal(e.frontend.ui, 'ui.json');
  assert.deepEqual(e.frontend.web, ['view.js', 'view.html', 'view.css', 'sidebar.html', 'addon.js']);
  for (const f of ['view.js', 'view.css', 'sidebar.html']) assert.equal((await srv.request('GET', `/ext/editor/${f}`)).status, 200, f);
  const ui = JSON.parse(fs.readFileSync(path.join(EXT, 'ui.json'), 'utf8'));
  const block = ui.root.children.find(n => n.type === 'web');
  assert.equal(block.src, 'view.js');
  assert.equal(block.params.goto, '$state.open'); // aperta da un'altra sezione con { project, path, line }
});
