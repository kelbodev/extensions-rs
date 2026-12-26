// Language service di Angular con l'editor: progetto Angular (template esterno e inline, accanto al
// server TypeScript) e progetto senza Angular, dove il provider non compare.
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const http = require('http');
const kit = require('../../testkit');
// con l'editor, che è in Rust (Kelbo 3): senza Kelbo 3 i test si saltano
if (kit.missing) { test('language server', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
const EDITOR = kit.build(path.join(__dirname, '..', '..', 'editor'));
const LSP_TS = kit.build(path.join(__dirname, '..', '..', 'lsp-typescript'));
const MODULES = path.join(__dirname, '..', '..', '..', 'node_modules');
const NODE_OK = (([a, b]) => (a === 22 && b >= 22) || (a === 24 && b >= 15) || a >= 26)(process.versions.node.split('.').map(Number));
let srv;
const dirs = {};
const post = (project, op, body) => srv.request('POST', `/api/ext/editor/projects/${project}/lsp/${op}`, { body });
const sleep = ms => new Promise(ok => setTimeout(ok, ms));

function waitEvent(project, match, timeout = 60000) {
  return new Promise((ok, fail) => {
    const req = http.get({ host: '127.0.0.1', port: srv.port, path: `/api/ext/editor/projects/${project}/lsp/events`, headers: { Accept: 'text/event-stream', Host: `127.0.0.1:${srv.port}` } }, res => {
      let buf = '';
      res.setEncoding('utf8').on('data', d => {
        buf += d;
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const line = buf.slice(0, i).split('\n').find(l => l.startsWith('data: '));
          buf = buf.slice(i + 2);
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

const FILES = {
  'angular.json': JSON.stringify({ version: 1, projects: { app: { projectType: 'application', root: '', sourceRoot: 'src', architect: {} } } }),
  'tsconfig.json': JSON.stringify({ compilerOptions: { strict: true, target: 'ES2022', module: 'preserve', moduleResolution: 'bundler', skipLibCheck: true, lib: ['ES2022', 'dom'] }, angularCompilerOptions: { strictTemplates: true }, include: ['src/**/*.ts'] }),
  'src/app/user-card.component.ts': "import { Component, input, output } from '@angular/core';\n\n@Component({\n  selector: 'app-user-card',\n  template: `<div>{{ name() }} <button (click)=\"selected.emit(name())\">ok</button></div>`,\n})\nexport class UserCardComponent {\n  name = input.required<string>();\n  selected = output<string>();\n}\n",
  'src/app/app.component.ts': "import { Component } from '@angular/core';\nimport { UpperCasePipe } from '@angular/common';\nimport { UserCardComponent } from './user-card.component';\n\n@Component({\n  selector: 'app-root',\n  imports: [UserCardComponent, UpperCasePipe],\n  templateUrl: './app.component.html',\n})\nexport class AppComponent {\n  title = 'kelbo';\n  users = [{ name: 'Ada' }, { name: 'Grace' }];\n\n  pick(name: string) {\n    console.log(name);\n  }\n}\n",
  'src/app/app.component.html': '<h1>{{ title | uppercase }}</h1>\n@for (u of users; track u.name) {\n  <app-user-card [name]="u.name" (selected)="pick($event)" />\n}\n<p>{{ titel }}</p>\n',
  'src/index.html': '<!doctype html>\n<html><body><app-root></app-root></body></html>\n',
};

function makeProject(name, angular) {
  const dir = tmpDir(`kelbo-lspng-${name}-`);
  for (const [f, text] of Object.entries(angular ? FILES : { 'index.html': '<p>ciao</p>\n', 'tsconfig.json': '{}', 'main.ts': 'export const x = 1;\n' })) {
    fs.mkdirSync(path.dirname(path.join(dir, f)), { recursive: true });
    fs.writeFileSync(path.join(dir, f), text);
  }
  fs.mkdirSync(path.join(dir, 'node_modules', '@angular'), { recursive: true });
  fs.symlinkSync(path.join(MODULES, 'typescript'), path.join(dir, 'node_modules', 'typescript'), 'dir');
  if (angular) {
    for (const p of ['@angular/core', '@angular/common', 'rxjs', 'tslib']) if (fs.existsSync(path.join(MODULES, p))) fs.symlinkSync(path.join(MODULES, p), path.join(dir, 'node_modules', p), 'dir');
  }
  dirs[name] = dir;
  return { id: name, label: name, path: dir };
}

before(async () => {
  srv = await startServer({ projects: [makeProject('ng', true), makeProject('plain', false)] }, { install: [EDITOR, LSP_TS, EXT] });
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-ng' } });
});
after(async () => { await srv?.stop(); for (const d of Object.values(dirs)) fs.rmSync(d, { recursive: true, force: true }); });

const KEY = 'ng|lsp-angular/angular';
async function req(file, method, params) {
  for (let i = 0; i < 30; i++) { // il progetto può essere ancora in caricamento
    const x = await post('ng', 'request', { server: KEY, path: file, method, params });
    assert.equal(x.status, 200, x.text);
    const r = x.json.result;
    if (r && (!Array.isArray(r) || r.length) && (!r.items || r.items.length) && (!r.changes || r.changes.length)) return r;
    await sleep(500);
  }
  return null;
}

test('template esterno: errori, completamento, hover, definizione verso il componente', { timeout: 120000, skip: !NODE_OK && 'Node troppo vecchio per @angular/language-server' }, async () => {
  const file = 'src/app/app.component.html';
  const text = fs.readFileSync(path.join(dirs.ng, file), 'utf8');
  const diag = waitEvent('ng', e => e.type === 'diagnostics' && e.data.path === file && e.data.diagnostics.some(d => /titel/.test(d.message)));
  const r = await post('ng', 'open', { path: file, content: text, locale: 'en' });
  assert.equal(r.status, 200, r.text);
  const s = r.json.servers.find(x => x.key === KEY);
  assert.equal(s?.state, 'ready', JSON.stringify(r.json.servers));
  assert.equal(r.json.servers.length, 1); // nei .html solo Angular
  const d = (await diag).data.diagnostics.find(x => /titel/.test(x.message));
  assert.equal(d.range.start.line, 4);
  assert.match(d.message, /title/); // "Did you mean 'title'?"
  const comp = await req(file, 'textDocument/completion', { position: { line: 4, character: 6 }, context: { triggerKind: 1 } });
  const labels = (comp.items || comp).map(i => i.label);
  assert.ok(['title', 'users', 'pick'].every(l => labels.includes(l)), labels.join(','));
  const hover = await req(file, 'textDocument/hover', { position: { line: 0, character: 9 } });
  assert.match(JSON.stringify(hover.contents), /AppComponent\.title: string/);
  const def = await req(file, 'textDocument/definition', { position: { line: 2, character: 46 } });
  assert.equal(def[0].path, 'src/app/app.component.ts');
  assert.equal(def[0].range.start.line, 13);
  const tag = await req(file, 'textDocument/definition', { position: { line: 2, character: 4 } });
  assert.equal(tag[0].path, 'src/app/user-card.component.ts');
});

test('.ts del componente: Angular accanto a TypeScript, errori nel template inline, rinomina nei template', { timeout: 120000, skip: !NODE_OK && 'Node troppo vecchio per @angular/language-server' }, async () => {
  const file = 'src/app/user-card.component.ts';
  const text = fs.readFileSync(path.join(dirs.ng, file), 'utf8').replace('{{ name() }}', '{{ nome() }}');
  const diag = waitEvent('ng', e => e.type === 'diagnostics' && e.data.path === file && e.data.diagnostics.some(d => /nome/.test(d.message)));
  const r = await post('ng', 'open', { path: file, content: text, locale: 'en' });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.servers.map(x => x.key).sort(), [KEY, 'ng|lsp-typescript/typescript']);
  assert.equal((await diag).data.diagnostics.find(x => /nome/.test(x.message)).range.start.line, 4);
  // fuori dal template Angular non risponde: niente doppioni con TypeScript
  const out = await post('ng', 'request', { server: KEY, path: file, method: 'textDocument/hover', params: { position: { line: 7, character: 3 } } });
  assert.ok(!out.json.result);
  // rinomina di una proprietà usata nel template esterno: anche il .html
  const app = 'src/app/app.component.ts';
  assert.equal((await post('ng', 'open', { path: app, content: fs.readFileSync(path.join(dirs.ng, app), 'utf8') })).status, 200);
  const ren = await req(app, 'textDocument/rename', { position: { line: 10, character: 3 }, newName: 'heading' });
  assert.deepEqual(ren.changes.map(c => c.path).sort(), ['src/app/app.component.html', app]);
});

test('progetto senza Angular: il provider non compare, nemmeno come non disponibile', async () => {
  assert.equal((await srv.request('GET', '/api/ext/editor/projects/plain/file?path=index.html')).json.languageServer, false);
  const r = await post('plain', 'open', { path: 'main.ts', content: 'export const x = 1;\n' });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.servers.map(x => x.key), ['plain|lsp-typescript/typescript']);
  // nel progetto Angular anche gli .html fuori dai componenti hanno il server
  assert.equal((await srv.request('GET', '/api/ext/editor/projects/ng/file?path=src%2Findex.html')).json.languageServer, true);
});
