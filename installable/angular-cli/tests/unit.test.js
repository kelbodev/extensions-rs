// Le regole di Angular CLI attraverso le rotte (prima erano test diretti di angular.js):
// workspace, collezioni, campi dagli schema.json veri di @schematics/angular, validazione,
// argomenti passati a ng (registrati dalla CLI finta), cartelle, lettura dell'output
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
// in Rust: Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('angular-cli: regole', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;
const { makeWorkspace, calls, write } = require('./workspace');

const DIR = path.join(__dirname, '..');
const EXT = process.env.JS_BASELINE ? DIR : kit.build(DIR);
let srv, dir;
const api = (method, p, body) => srv.request(method, `/api/ext/angular-cli${p}`, body !== undefined ? { body } : {});
const schema = async (name, collection = '@schematics/angular') => (await api('GET', `/projects/shop/schematic?collection=${encodeURIComponent(collection)}&name=${name}`)).json;
// argomenti di ng generate dell'anteprima, senza --dry-run e --interactive=false
const preview = async body => {
  const r = await api('POST', '/projects/shop/preview', body);
  if (r.status !== 200) return { code: r.json.code.replace('angular-cli.', '') };
  return { args: calls(dir).at(-1).args.filter(a => a !== '--dry-run' && a !== '--interactive=false'), json: r.json };
};

before(async () => {
  dir = makeWorkspace(tmpDir('kelbo-ng-unit-'), { git: false });
  const bare = makeWorkspace(tmpDir('kelbo-ng-bare-'), { install: false, git: false });
  for (const d of ['src/app/features/orders', 'src/app/node_modules', 'src/.hidden']) fs.mkdirSync(path.join(dir, d), { recursive: true });
  srv = await startServer({ projects: [{ id: 'shop', label: 'Shop', path: dir }, { id: 'bare', label: 'Bare', path: bare }] }, { install: [EXT] });
});
after(async () => { await srv?.stop(); });

test('workspace: progetti, predefiniti, versioni, CLI del progetto', async () => {
  const ws = (await api('GET', '/projects/shop/workspace')).json;
  assert.deepEqual(ws.projects.map(p => [p.name, p.type, p.defaultPath]), [['shop', 'application', 'src/app'], ['ui-kit', 'library', 'projects/ui-kit/src/lib']]);
  assert.equal(ws.defaultProject, 'shop');
  assert.deepEqual([ws.cli, ws.core, ws.installed], ['20.1.0', '20.1.2', true]);
  assert.ok(!('ngBin' in ws));
  const c = await schema('component');
  assert.deepEqual(c.defaults.shop, { style: 'scss', skipTests: true });
  assert.deepEqual(c.defaults['ui-kit'], { style: 'scss' });
  assert.equal((await api('GET', '/projects/bare/workspace')).json.installed, false);
});

test('collezioni: @schematics/angular prima, poi le dipendenze con schematic; nascosti e privati esclusi', async () => {
  const { collections } = (await api('GET', '/projects/shop/workspace')).json;
  assert.deepEqual(collections.map(c => c.name), ['@schematics/angular', 'my-schematics']);
  const names = collections[0].schematics.map(s => s.name);
  for (const n of ['component', 'service', 'directive', 'pipe', 'guard', 'interceptor', 'resolver', 'class', 'interface', 'enum', 'module', 'environments', 'config', 'application', 'library']) assert.ok(names.includes(n), n);
  for (const n of ['ng-new', 'workspace', 'private-e2e', 'server', 'ssr']) assert.ok(!names.includes(n), n);
  assert.deepEqual(collections[0].schematics.find(s => s.name === 'component').aliases, ['c']);
  assert.deepEqual(collections[1].schematics.map(s => s.name), ['migrate-things', 'ng-add', 'store']);
  assert.equal((await api('GET', '/projects/shop/schematic?collection=..%2Fevil&name=x')).json.code, 'angular-cli.schematic_invalid');
});

test('campi dal vero schema.json: nome posizionale, enum, liste, senza project e path', async () => {
  const c = await schema('component');
  assert.equal(c.positional.name, 'name');
  assert.equal(c.positional.required, true);
  const byName = Object.fromEntries(c.fields.map(f => [f.name, f]));
  assert.ok(!byName.project && !byName.path && !byName.name);
  assert.deepEqual([byName.style.type, byName.style.choices.includes('scss'), byName.style.default], ['enum', true, 'css']);
  assert.equal(byName.skipTests.type, 'boolean');
  assert.equal(byName.selector.format, 'html-selector');
  const g = (await schema('guard')).fields.find(f => f.name === 'implements');
  assert.deepEqual([g.type, g.default], ['list', ['CanActivate']]);
  const cfg = await schema('config');
  assert.deepEqual([cfg.positional.name, cfg.positional.type], ['type', 'enum']);
});

test('argomenti: solo le opzioni cambiate rispetto ai predefiniti; valori validati', async () => {
  const base = { schematic: 'component', project: 'shop' };
  let r = await preview({ ...base, name: 'features/orders/order-list', options: { style: 'scss', skipTests: true, changeDetection: 'OnPush', standalone: true, export: false, flat: true } });
  assert.deepEqual(r.args, ['generate', '@schematics/angular:component', 'features/orders/order-list', '--project=shop', '--change-detection=OnPush', '--flat']);
  r = await preview({ ...base, name: 'x', options: { skipTests: false, style: 'less' } });
  assert.deepEqual(r.args.slice(4), ['--no-skip-tests', '--style=less']);
  r = await preview({ ...base, schematic: 'guard', name: 'auth', options: { implements: ['CanActivate', 'CanMatch'] } });
  assert.deepEqual(r.args.slice(4), ['--implements=CanActivate', '--implements=CanMatch']);
  for (const [extra, code] of [
    [{ name: '../fuori' }, 'name_invalid'], [{ name: '/assoluto' }, 'name_invalid'], [{ name: '--force' }, 'name_invalid'], [{ name: 'a b' }, 'name_invalid'], [{ name: '' }, 'name_required'],
    [{ options: { style: 'foo' } }, 'option_invalid'], [{ options: { skipTests: 'yes' } }, 'option_invalid'], [{ options: { prefix: 'a\nb' } }, 'option_invalid'],
    [{ options: { selector: 'Not a selector!' } }, 'option_invalid'], [{ options: { unknown: 1 } }, 'option_unknown'], [{ project: 'altro' }, 'project_invalid'],
  ]) assert.equal((await preview({ ...base, name: 'ok', ...extra })).code, code, JSON.stringify(extra));
  assert.equal((await preview({ ...base, name: 'ok', collection: '../x' })).code, 'schematic_invalid');
  assert.deepEqual((await preview({ ...base, schematic: 'config', name: 'karma' })).args.slice(2, 3), ['karma']);
  assert.equal((await preview({ ...base, schematic: 'config', name: 'webpack' })).code, 'option_invalid');
});

test('output: file creati e modificati, conflitti, pacchetti', async () => {
  const r = await preview({ schematic: 'component', name: 'widgets/card' });
  assert.deepEqual(r.json.files.map(f => [f.action, f.path]).slice(0, 2), [['create', 'src/app/widgets/card/card.ts'], ['create', 'src/app/widgets/card/card.html']]);
  assert.ok(r.json.files.every(f => typeof f.bytes === 'number'));
  write(dir, 'src/app/clash/clash.ts', 'altro\n');
  const clash = (await api('POST', '/projects/shop/preview', { schematic: 'component', name: 'clash' })).json;
  assert.equal(clash.ok, false);
  assert.deepEqual(clash.conflicts, ['src/app/clash/clash.ts']);
  assert.ok(clash.files.find(f => f.path === 'src/app/clash/clash.ts').conflict);
  for (const ok of ['@angular/material', '@ngrx/store@19', 'lodash@^4.17.0', 'tailwindcss@latest']) assert.equal((await api('GET', `/projects/shop/add-options?package=${encodeURIComponent(ok)}`)).status, 200, ok);
  for (const bad of ['--registry=x', 'a b', '@x', 'pkg@1;rm', '']) assert.equal((await api('GET', `/projects/shop/add-options?package=${encodeURIComponent(bad)}`)).json.code, 'angular-cli.package_invalid', bad);
});

test('cartella: predefinita del progetto, cartelle dei sorgenti, --path solo se diversa', async () => {
  const { folders } = (await api('GET', '/projects/shop/folders')).json;
  assert.ok(folders.includes('src/app/features/orders'));
  assert.ok(!folders.some(f => f.includes('node_modules') || f.includes('.hidden')));
  assert.equal((await schema('component')).pathOption, 'path');
  assert.equal((await schema('config')).pathOption, null);
  const base = { schematic: 'component', project: 'shop', name: 'box' };
  assert.ok((await preview({ ...base, folder: 'src/app/features/orders' })).args.includes('--path=src/app/features/orders'));
  assert.ok(!(await preview({ ...base, folder: 'src/app/' })).args.some(a => a.startsWith('--path')));
  assert.ok((await preview({ ...base, folder: './src/shared/nuova' })).args.includes('--path=src/shared/nuova'));
  for (const bad of ['../fuori', '/etc', 'src/../..', 'C:/x', 'src/a b', '--force']) assert.equal((await preview({ ...base, folder: bad })).code, 'folder_invalid', bad);
  assert.equal((await preview({ ...base, schematic: 'config', name: 'karma', folder: 'src/x' })).code, 'folder_unsupported');
});

test('progetto del workspace solo per gli schematic che hanno l\'opzione (migrazioni senza)', async () => {
  assert.equal((await schema('component')).projectOption, 'project');
  const migrate = await schema('migrate-things', 'my-schematics');
  assert.equal(migrate.projectOption, null);
  assert.deepEqual(migrate.fields.map(f => f.name), ['mode', 'path']);
  const r = await preview({ collection: 'my-schematics', schematic: 'migrate-things', project: 'shop', options: { mode: 'prune-ng-modules', path: 'src/app' } });
  assert.deepEqual(r.args, ['generate', 'my-schematics:migrate-things', '--mode=prune-ng-modules', '--path=src/app']);
});
