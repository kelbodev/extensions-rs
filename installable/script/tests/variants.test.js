// Script: cartelle di deploy, script nella radice del progetto, script fish, copie degli script
// (stesso file con nome e argomenti propri, salvate nella config)
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const kit = require('../../testkit');
// in Rust: Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('script', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, mcpClient } = kit;

const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));
const WIN = process.platform === 'win32';
const FISH = (() => { try { return execFileSync('sh', ['-c', 'command -v fish'], { encoding: 'utf8' }).trim(); } catch { return null; } })();
const wait = ms => new Promise(r => setTimeout(r, ms));

let srv, mcp, dir;
const write = (rel, text, mode) => {
  const file = path.join(dir, rel);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
  if (mode) fs.chmodSync(file, mode);
};
const api = (method, p, body) => srv.request(method, `/api/ext/script${p}`, { body });
async function finished(id) {
  for (let i = 0; i < 100; i++) {
    const pd = (await api('GET', '/processes')).json.find(x => x.id === id);
    if (pd && !pd.running) return pd;
    await wait(100);
  }
  throw new Error('il processo non termina');
}
const mcpCall = async (name, args = {}) => JSON.parse((await mcp.callTool({ name, arguments: args })).content[0].text);
const outputOf = async id => (await srv.request('GET', `/api/ext/script/processes/${id}/stream`)).events.filter(e => typeof e.data === 'string').map(e => e.data).join('');

before(async () => {
  dir = tmpDir('kelbo-script-var-');
  write('deploy/publish-production.sh', 'echo "publish $1 $2"\n');
  write('deploy/notes.md', '# no\n');
  write('release.sh', 'echo release\n');
  write('setup.fish', 'echo "fish $argv[1]" (string upper ok)\n');
  write('cli', "#!/usr/bin/env node\nconsole.log('cli');\n", 0o755);
  write('notexec', "#!/usr/bin/env node\nconsole.log('no');\n", 0o644);
  write('vite.config.ts', 'export default {};\n');
  write('.hidden.sh', 'echo no\n');
  write('lib/inner.sh', 'echo no\n');
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: dir }] }, { install: [EXT] });
  mcp = await mcpClient(srv);
});
after(async () => { await mcp?.close(); await srv?.stop(); });

test('cartella deploy e radice del progetto: solo script di shell ed eseguibili con #!', async () => {
  const { projects } = (await srv.request('GET', '/api/core/projects')).json;
  assert.ok(projects.find(p => p.id === 'app').traitsActive.includes('scripts'), 'deploy/ dà il tratto');
  const r = await api('GET', '/projects/app/scripts');
  assert.deepEqual(r.json.folders, ['deploy']);
  const byId = Object.fromEntries(r.json.scripts.map(s => [s.id, s]));
  assert.ok(['bash', 'zsh', 'sh'].includes(byId['deploy/publish-production.sh']?.runner)); // la shell di default
  assert.equal(byId['release.sh']?.folder, '.');
  assert.ok(byId['setup.fish'], 'i .fish della radice');
  for (const id of ['vite.config.ts', '.hidden.sh', 'lib/inner.sh', 'deploy/notes.md', 'inner.sh']) assert.ok(!byId[id], id);
  if (!WIN) {
    assert.equal(byId.cli?.runner, 'node');
    assert.ok(!byId.notexec, 'con #! ma senza permesso di esecuzione');
  }
  // dalla radice si avvia come gli altri
  const run = await api('POST', '/projects/app/run', { script: 'release.sh' });
  assert.equal(run.status, 200, run.text);
  assert.equal((await finished(run.json.id)).exitCode, 0);
  assert.match(await outputOf(run.json.id), /release/);
});

test('script fish: con fish, gli argomenti come $argv', { skip: WIN || !FISH ? 'fish non installato' : false }, async () => {
  const s = (await api('GET', '/projects/app/scripts')).json.scripts.find(x => x.id === 'setup.fish');
  assert.deepEqual([s.runner, s.available], ['fish', true]);
  const r = await api('POST', '/projects/app/run', { script: 'setup.fish', args: ['due parole'] });
  assert.equal((await finished(r.json.id)).exitCode, 0);
  assert.match(await outputOf(r.json.id), /fish due parole OK/);
});

test('copie: create, avviate con i loro argomenti, modificate, eliminate, validate', async () => {
  let r = await api('POST', '/projects/app/variants', { script: 'deploy/publish-production.sh', label: 'Pubblica (dry run)', args: ['--dry-run', 'due parole'] });
  assert.equal(r.status, 200, r.text);
  const v = r.json;
  assert.match(v.id, /^[a-z0-9]{8,32}$/);
  r = await api('POST', '/projects/app/variants', { script: 'deploy/publish-production.sh', label: 'Pubblica senza argomenti' });
  const plain = r.json;
  assert.deepEqual(plain.args, []);
  r = await api('POST', '/projects/app/variants', { script: 'release.sh', label: 'Release' });
  // in ordine: quelle dello stesso script vicine
  assert.deepEqual(srv.readConfig().scriptVariants.app.map(x => x.label), ['Pubblica (dry run)', 'Pubblica senza argomenti', 'Release']);
  assert.deepEqual((await api('GET', '/projects/app/scripts')).json.variants.map(x => x.id).slice(0, 2), [v.id, plain.id]);

  // avvio: script e argomenti dalla copia (quelli nel corpo non contano)
  r = await api('POST', '/projects/app/run', { variant: v.id, script: 'release.sh', args: ['x'] });
  assert.equal(r.status, 200, r.text);
  const pd = await finished(r.json.id);
  assert.deepEqual([pd.script, pd.args, pd.variant], ['deploy/publish-production.sh', ['--dry-run', 'due parole'], v.id]);
  assert.match(await outputOf(r.json.id), /publish --dry-run due parole/);
  // riavvio: resta la stessa copia
  assert.equal((await api('POST', `/processes/${r.json.id}/restart`, {})).status, 200);
  assert.equal((await finished(r.json.id)).variant, v.id);

  r = await api('PUT', `/projects/app/variants/${v.id}`, { label: 'Pubblica', args: ['--force'] });
  assert.deepEqual([r.json.label, r.json.args, r.json.script], ['Pubblica', ['--force'], 'deploy/publish-production.sh']);

  // validazione
  assert.equal((await api('POST', '/projects/app/variants', { script: 'nope.sh', label: 'x' })).status, 404);
  assert.equal((await api('POST', '/projects/app/variants', { script: 'release.sh', label: '  ' })).json.code, 'script.variant_label');
  assert.equal((await api('POST', '/projects/app/variants', { script: 'release.sh', label: 'x', args: 'a b' })).json.code, 'script.args_invalid');
  assert.equal((await api('POST', '/projects/app/run', { variant: 'zzzzzzzzzzzz' })).status, 404);
  assert.equal((await api('PUT', '/projects/app/variants/zzzzzzzzzzzz', { label: 'x' })).status, 404);

  // MCP: le copie nell'elenco, avvio di una copia
  const list = await mcpCall('script_list', { project: 'app' });
  assert.ok(list.projects[0].variants.some(x => x.id === v.id));
  const started = await mcpCall('script_run', { project: 'app', variant: plain.id });
  assert.equal(started.process.variant, plain.id);
  await finished(started.process.id);

  // pannello Progetti: le copie sono dati collegati al progetto
  const links = (await srv.request('GET', '/api/core/projects/app/links')).json;
  assert.ok(JSON.stringify(links).includes('3'), JSON.stringify(links));

  assert.equal((await api('DELETE', `/projects/app/variants/${v.id}`)).status, 200);
  assert.deepEqual(srv.readConfig().scriptVariants.app.map(x => x.label), ['Pubblica senza argomenti', 'Release']);
  await api('DELETE', `/projects/app/variants/${plain.id}`);
  const last = srv.readConfig().scriptVariants.app[0].id;
  await api('DELETE', `/projects/app/variants/${last}`);
  assert.deepEqual(srv.readConfig().scriptVariants, {});
});

test('copie nell\'import: sezione validata', async () => {
  const imp = config => srv.request('POST', '/api/core/config/import', { body: { mode: 'merge', config } });
  let r = await imp({ scriptVariants: { app: [{ id: 'abcdef123456', script: 'release.sh', label: 'Da import', args: ['a'] }] } });
  assert.equal(r.status, 200, r.text);
  assert.equal(srv.readConfig().scriptVariants.app[0].label, 'Da import');
  // in aggiunta: le copie nuove dello stesso progetto si aggiungono
  r = await imp({ scriptVariants: { app: [{ id: 'abcdef123456', script: 'release.sh', label: 'Doppia', args: [] }, { id: 'fedcba654321', script: 'release.sh', label: 'Seconda', args: [] }] } });
  assert.deepEqual(srv.readConfig().scriptVariants.app.map(v => v.label), ['Da import', 'Seconda']);
  r = await imp({ scriptVariants: { app: [{ id: 'X', script: 'release.sh', label: 'x', args: [] }] } });
  assert.notEqual(r.status, 200);
  r = await imp({ scriptVariants: { app: [{ id: 'aaaaaaaabbbb', script: 'release.sh', label: 'x', args: 'a' }] } });
  assert.notEqual(r.status, 200);
});

test('sezione nativa: progetti, script per cartella, copie, avvio con argomenti e finestra dell\'output', { skip: WIN }, async () => {
  const projects = (await api('GET', '/native/projects')).json;
  assert.equal(projects.find(p => p.id === 'app')?.label, 'App');
  let r = await api('POST', '/native/saveVariant', { project: 'app', script: 'deploy/publish-production.sh', label: 'Nativa', args: "--x 'due parole'" });
  assert.equal(r.json.ui.close, true);
  let view = (await api('GET', '/native/view?project=app')).json;
  const deploy = view.groups.find(g => g.folder === 'deploy/');
  const copy = deploy.rows.find(x => x.variant && x.label === 'Nativa');
  assert.equal(copy.args, "--x 'due parole'");
  assert.equal(view.empty, '');
  assert.equal((await api('GET', '/native/view?project=app&q=nessuno')).json.empty, 'noMatch');
  r = await api('POST', '/native/run', { project: 'app', script: 'deploy/publish-production.sh', args: "uno 'due tre'" });
  assert.equal(r.json.ui.open, 'logs');
  assert.equal(r.json.ui.set.logId, r.json.id);
  await finished(r.json.id);
  const log = (await api('GET', `/processes/${r.json.id}/log-text`)).json;
  assert.match(log.text, /publish uno due tre/);
  view = (await api('GET', '/native/view?project=app')).json;
  const row = view.groups.find(g => g.folder === 'deploy/').rows.find(x => !x.variant && x.script === 'deploy/publish-production.sh');
  assert.equal(row.lastId, r.json.id);
  assert.equal(row.tone, 'accent');
  r = await api('POST', '/native/deleteVariant', { project: 'app', id: copy.variantId });
  assert.equal(r.json.ui.toast.text.key, 'variant.deleted');
});
