// Interfaccia nativa senza un daemon Docker: vista con l'avviso, file compose con servizi,
// problemi e variabili nella lingua chiesta, correzione e servizio da un modello salvati sul
// file, YAML aperto, rifiutato se cambiato sul disco e salvato, nuovo file, azioni rifiutate
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { startServer, tmpDir } = require('../../testkit');

const EXT = path.join(__dirname, '..');
const COMPOSE = `services:
  db:
    image: postgres:16
    environment:
      POSTGRES_PASSWORD: \${DB_PASSWORD}
  api:
    image: node:22
    depends_on: [db]
`;
let root, srv;
before(async () => {
  root = tmpDir('kelbo-docker-native-');
  fs.mkdirSync(path.join(root, 'shop'));
  fs.writeFileSync(path.join(root, 'shop', 'compose.yaml'), COMPOSE);
  fs.mkdirSync(path.join(root, 'vuoto'));
  srv = await startServer({ projects: [{ id: 'shop', label: 'Shop', path: path.join(root, 'shop') }, { id: 'vuoto', label: 'Vuoto', path: path.join(root, 'vuoto') }] },
    { install: [EXT], env: { KELBO_DOCKER: path.join(root, 'no-docker') } });
});
after(() => srv.stop());

const get = async (p, q = {}) => (await srv.request('GET', `/api/ext/docker/native/${p}?` + new URLSearchParams(q))).json;
const op = (name, body = {}) => srv.request('POST', `/api/ext/docker/native/${name}`, { body });

test('vista senza Docker: avviso, file dei progetti, nessun container', async () => {
  const v = await get('view', { lang: 'it' });
  assert.equal(v.daemon, false);
  assert.equal(v.error.code, 'docker.docker_missing');
  assert.deepEqual(v.files.map(f => [f.project, f.file]), [['shop', 'compose.yaml']]);
  assert.equal(v.noContainers, false);
  assert.deepEqual(v.projects.map(p => p.value), ['shop', 'vuoto']);
});

test('file compose: servizi, problemi e variabili tradotti', async () => {
  const f = await get('file', { project: 'shop', file: 'compose.yaml', lang: 'it' });
  assert.deepEqual(f.services.map(s => s.name), ['db', 'api']);
  assert.equal(f.services[0].state, 'non creato');
  assert.equal(f.services[1].deps, 'dipende da db');
  assert.deepEqual(f.missing, [{ name: 'DB_PASSWORD' }]);
  const ready = f.issues.find(i => i.hasFix && i.issue.fix === 'wait_healthy');
  assert.ok(ready, JSON.stringify(f.issues));
  assert.match(ready.text, /api/);
  const en = await get('file', { project: 'shop', file: 'compose.yaml', lang: 'en' });
  assert.equal(en.services[0].state, 'not created');
  assert.ok(en.templates.some(t => t.value === 'redis' && t.label === 'Redis'));
  const fixed = await op('fix', { project: 'shop', file: 'compose.yaml', issue: ready.issue });
  assert.equal(fixed.status, 200, JSON.stringify(fixed.json));
  assert.match(fs.readFileSync(path.join(root, 'shop', 'compose.yaml'), 'utf8'), /service_healthy/);
  const added = await op('addTemplate', { project: 'shop', file: 'compose.yaml', template: 'redis' });
  assert.equal(added.json.ui.toast.text.params.service, 'redis');
  assert.ok((await get('file', { project: 'shop', file: 'compose.yaml' })).services.some(s => s.name === 'redis'));
});

test('YAML: aperto, conflitto sul disco, salvato; nuovo file', async () => {
  const opened = (await op('openYaml', { project: 'shop', file: 'compose.yaml' })).json.ui;
  assert.equal(opened.open, 'yaml');
  const { yaml, yamlHash } = opened.set;
  const p = path.join(root, 'shop', 'compose.yaml');
  fs.writeFileSync(p, yaml + '# cambiato fuori\n');
  const clash = await op('saveYaml', { project: 'shop', file: 'compose.yaml', text: yaml, hash: yamlHash });
  assert.equal(clash.status, 409);
  const again = (await op('openYaml', { project: 'shop', file: 'compose.yaml' })).json.ui.set;
  const saved = await op('saveYaml', { project: 'shop', file: 'compose.yaml', text: again.yaml + '# ok\n', hash: again.yamlHash });
  assert.equal(saved.status, 200);
  assert.match(fs.readFileSync(p, 'utf8'), /# ok\n$/);
  assert.equal((await op('saveYaml', { project: 'shop', file: 'compose.yaml', text: 'a: [', hash: saved.json.ui.set.yamlHash })).status, 400);
  const nf = await op('newFile', { project: 'vuoto', file: 'docker-compose.yml' });
  assert.equal(nf.json.ui.set.file, 'docker-compose.yml');
  assert.ok(fs.existsSync(path.join(root, 'vuoto', 'docker-compose.yml')));
  assert.equal((await op('newFile', { project: 'vuoto', file: '../fuori/compose.yaml' })).status, 400);
});

test('azioni e comandi rifiutati prima di docker', async () => {
  assert.equal((await op('container', { id: 'x; rm -rf /', action: 'stop' })).status, 400);
  assert.equal((await op('container', { id: 'web', action: 'exec' })).status, 400);
  assert.equal((await op('compose', { project: 'shop', file: 'compose.yaml', action: 'exec' })).status, 400);
  assert.equal((await op('qualcosa')).status, 400);
  assert.equal((await get('job', { id: 'nessuno' })).none, true);
});
